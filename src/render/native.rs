//! Resolve images *after* the normal Ratatui composition. Snapshots, scrolling,
//! drawers and modals move or overwrite the same cells as in halfblock mode.
//! Only surviving cells may become terminal image commands.
mod wire;

use super::cover_pipeline::Format;
use super::wake::WakeSignal;
use crate::data::config::GraphicsProtocol;
use image::{DynamicImage, RgbaImage};
use ratatui::{
    backend::Backend,
    buffer::{Buffer, Cell, CellDiffOption},
    layout::{Position, Rect},
    style::Color,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
};

const CLIP_BYTES: usize = 8 * 1024 * 1024;
const CLIP_ENTRIES: usize = 48;
const MAX_PENDING: usize = 4;
// Must have normal single-cell width even when clipped or skipped: Ratatui
// reads the *previous* symbol's width when text replaces a raster. RGB carries
// the image and source offset until compose() consumes this private marker.
const PIXEL: &str = "\u{f0000}";

fn color(n: u32) -> Color {
    let [_, r, g, b] = n.to_be_bytes();
    Color::Rgb(r, g, b)
}

fn index(c: Color) -> Option<u32> {
    if let Color::Rgb(r, g, b) = c {
        Some(u32::from_be_bytes([0, r, g, b]))
    } else {
        None
    }
}

fn payload(s: &str) -> Cell {
    let mut cell = Cell::EMPTY;
    cell.set_symbol(s);
    cell
}

#[derive(Debug)]
pub(super) struct Photo {
    id: u32,
    format: Format,
    area: Rect,
    full: Arc<Cell>,
    // Kitty needs only one transmission. Other protocols can require arbitrary
    // rectangular cuts, even when the top left cell is hidden by an overlay.
    pixels: Option<RgbaImage>,
}

impl Photo {
    pub(super) fn prepare(
        pixels: DynamicImage,
        format: Format,
        cells: &mut Buffer,
    ) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = (NEXT
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(std::process::id().wrapping_mul(7919))
            % 0xff_ffff)
            + 1;
        let pixels = pixels.into_rgba8();
        let (data, pixels) = if format.protocol == GraphicsProtocol::Kitty {
            (wire::kitty(id, format.tmux, &pixels, cells)?, None)
        } else {
            for (offset, cell) in cells.content.iter_mut().enumerate() {
                cell.set_symbol(PIXEL)
                    .set_fg(color(id))
                    .set_bg(color(offset as u32));
            }
            (wire::raster(&pixels, format)?, Some(pixels))
        };
        Some(Self {
            id,
            format,
            area: cells.area,
            full: Arc::new(payload(&data)),
            pixels,
        })
    }

    pub(super) fn bytes(&self) -> usize {
        self.full.symbol().len() + self.pixels.as_ref().map_or(0, |p| p.as_raw().len())
    }

    fn encode_crop(&self, source: Rect) -> Option<Arc<Cell>> {
        let (w, h) = self.format.cell;
        let crop = image::imageops::crop_imm(
            self.pixels.as_ref()?,
            u32::from(source.x) * u32::from(w),
            u32::from(source.y) * u32::from(h),
            u32::from(source.width) * u32::from(w),
            u32::from(source.height) * u32::from(h),
        )
        .to_image();
        Some(Arc::new(payload(&wire::raster(&crop, self.format)?)))
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
struct Clip {
    id: u32,
    source: Rect,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
struct Placement {
    clip: Clip,
    x: u16,
    y: u16,
}

#[derive(Debug)]
struct CropWorker {
    tx: mpsc::SyncSender<(Clip, Arc<Photo>)>,
    rx: mpsc::Receiver<(Clip, Option<Arc<Cell>>)>,
}

impl CropWorker {
    fn start(wake: WakeSignal) -> Self {
        let (tx, requests) = mpsc::sync_channel::<(Clip, Arc<Photo>)>(MAX_PENDING);
        let (results, rx) = mpsc::sync_channel(MAX_PENDING);
        std::thread::spawn(move || {
            while let Ok((key, photo)) = requests.recv() {
                let encoded = photo.encode_crop(key.source);
                if results.send((key, encoded)).is_err() {
                    break;
                }
                wake.notify();
            }
        });
        Self { tx, rx }
    }
}

#[derive(Debug)]
struct Entry {
    photo: Arc<Photo>,
    visible: bool,
    resident: bool,
}

#[derive(Default, Debug)]
struct Scene {
    images: HashMap<u32, Entry>,
    worker: Option<CropWorker>,
    pending: HashSet<Clip>,
    clips: VecDeque<(Clip, Option<Arc<Cell>>)>,
    previous: HashSet<Placement>,
    current: HashSet<Placement>,
    rects: Vec<Placement>,
    output: Vec<(u16, u16, Arc<Cell>)>,
    size: Rect,
}

/// One layer per output terminal, including both halves of a fullscreen slide.
#[derive(Clone, Default, Debug)]
pub(crate) struct Layer(Rc<RefCell<Scene>>);

impl Layer {
    pub(super) fn observe(&self, photo: &Arc<Photo>) {
        self.0
            .borrow_mut()
            .images
            .entry(photo.id)
            .or_insert_with(|| Entry {
                photo: Arc::clone(photo),
                visible: false,
                resident: false,
            });
    }

    pub(super) fn poll(&self) -> bool {
        let mut scene = self.0.borrow_mut();
        let s = &mut *scene;
        let Some(worker) = &s.worker else {
            return false;
        };
        let mut changed = false;
        while let Ok((key, result)) = worker.rx.try_recv() {
            s.pending.remove(&key);
            changed = true;
            if !s.images.contains_key(&key.id) {
                continue;
            }
            s.clips.push_front((key, result));
            let mut bytes = 0;
            let keep = s
                .clips
                .iter()
                .take(CLIP_ENTRIES)
                .take_while(|(_, result)| {
                    bytes += result.as_ref().map_or(0, |data| data.symbol().len());
                    bytes <= CLIP_BYTES
                })
                .count()
                .max(1);
            s.clips.truncate(keep);
        }
        changed
    }

    pub(super) fn compose(&self, buffer: &mut Buffer, wake: &WakeSignal) {
        let mut scene = self.0.borrow_mut();
        let s = &mut *scene;
        if s.images.is_empty() {
            return;
        }
        if buffer.area != s.size {
            s.previous.clear();
            s.size = buffer.area;
        }
        for entry in s.images.values_mut() {
            entry.visible = false;
        }
        s.rects.clear();
        let width = usize::from(buffer.area.width);
        for (dy, row) in buffer.content.chunks_mut(width.max(1)).enumerate() {
            let mut dx = 0;
            while dx < row.len() {
                let cell = &mut row[dx];
                if cell.symbol().starts_with(wire::PLACEHOLDER) {
                    if let Some(entry) = index(cell.fg).and_then(|id| s.images.get_mut(&id)) {
                        entry.visible = true;
                        if !entry.resident {
                            // Only the first *visible* placeholder uploads, never a snapshot.
                            let mut data =
                                String::with_capacity(entry.photo.full.symbol().len() + 16);
                            data.push_str(entry.photo.full.symbol());
                            data.push_str(cell.symbol());
                            cell.set_symbol(&data);
                            entry.resident = true;
                        }
                    }
                    dx += 1;
                    continue;
                }
                if cell.symbol() != PIXEL {
                    dx += 1;
                    continue;
                }
                let Some(entry) = index(cell.fg).and_then(|id| s.images.get_mut(&id)) else {
                    cell.reset();
                    dx += 1;
                    continue;
                };
                entry.visible = true;
                let id = entry.photo.id;
                let cols = u32::from(entry.photo.area.width);
                let base = index(cell.bg).unwrap_or(0);
                let (sx, sy) = ((base % cols) as u16, (base / cols) as u16);
                if sy >= entry.photo.area.height {
                    cell.reset();
                    dx += 1;
                    continue;
                }
                let start = dx;
                while dx < row.len() && dx - start < usize::from(entry.photo.area.width - sx) {
                    let c = &mut row[dx];
                    if c.symbol() != PIXEL
                        || index(c.fg) != Some(id)
                        || index(c.bg) != Some(base + (dx - start) as u32)
                    {
                        break;
                    }
                    c.set_char(' ').set_diff_option(CellDiffOption::Skip);
                    dx += 1;
                }
                if dx == start {
                    row[dx].reset();
                    dx += 1;
                    continue;
                }
                let x = buffer.area.x + start as u16;
                let y = buffer.area.y + dy as u16;
                let w = (dx - start) as u16;
                // Merge only identical horizontal runs with contiguous source rows.
                if let Some(last) = s.rects.iter_mut().rev().find(|r| {
                    let src = r.clip.source;
                    r.clip.id == id
                        && r.x == x
                        && r.y + src.height == y
                        && src.x == sx
                        && src.width == w
                        && src.bottom() == sy
                }) {
                    last.clip.source.height += 1;
                } else {
                    s.rects.push(Placement {
                        clip: Clip {
                            id,
                            source: Rect::new(sx, sy, w, 1),
                        },
                        x,
                        y,
                    });
                }
            }
        }
        for i in 0..s.rects.len() {
            let rect = s.rects[i];
            if s.previous.contains(&rect) {
                s.current.insert(rect);
                continue;
            }
            let photo = &s.images[&rect.clip.id].photo;
            let clip = rect.clip;
            let payload = if clip.source == photo.area {
                Some(Arc::clone(&photo.full))
            } else if let Some((_, v)) = s.clips.iter().find(|(key, _)| *key == clip) {
                v.clone()
            } else {
                if s.pending.len() < MAX_PENDING && !s.pending.contains(&clip) {
                    let worker = s
                        .worker
                        .get_or_insert_with(|| CropWorker::start(wake.clone()));
                    if worker.tx.try_send((clip, Arc::clone(photo))).is_ok() {
                        s.pending.insert(clip);
                    }
                }
                None
            };
            if let Some(data) = payload {
                s.output.push((rect.x, rect.y, data));
                s.current.insert(rect);
            } else {
                // Keep motion visible while the exact crop is being encoded. Never
                // stretch an obsolete crop across a newly uncovered modal or sidebar.
                preview_crop(buffer, rect, photo);
            }
        }
        std::mem::swap(&mut s.current, &mut s.previous);
        s.current.clear();
        s.images.retain(|_, entry| {
            if entry.visible || Arc::strong_count(&entry.photo) > 1 {
                return true;
            }
            if entry.resident {
                s.output.push((0, 0, clear(entry)));
            }
            false
        });
        s.clips.retain(|(key, _)| s.images.contains_key(&key.id));
    }

    pub(crate) fn flush<B: Backend>(
        &self,
        backend: &mut B,
        cursor: Option<Position>,
    ) -> Result<(), B::Error> {
        let mut scene = self.0.borrow_mut();
        if scene.output.is_empty() {
            return Ok(());
        }
        // Separate draws force a cursor move even for adjacent one-column fragments.
        for (x, y, data) in scene.output.drain(..) {
            backend.draw(std::iter::once((x, y, data.as_ref())))?;
        }
        // draw moves before writing the payload. Restore the frame's input cursor
        // once per batch without querying stdin while EventStream owns it.
        if let Some(position) = cursor {
            backend.set_cursor_position(position)?;
        }
        backend.flush()
    }

    pub(crate) fn release<B: Backend>(&self, backend: &mut B) -> Result<(), B::Error> {
        let mut scene = self.0.borrow_mut();
        scene.output.clear();
        for entry in scene.images.values().filter(|v| v.resident) {
            backend.draw(std::iter::once((0, 0, clear(entry).as_ref())))?;
        }
        scene.images.clear();
        backend.flush()
    }
}

fn clear(entry: &Entry) -> Arc<Cell> {
    Arc::new(payload(&wire::delete(
        entry.photo.id,
        entry.photo.format.tmux,
    )))
}

fn preview_crop(buffer: &mut Buffer, rect: Placement, photo: &Photo) {
    let Some(pixels) = &photo.pixels else {
        return;
    };
    let (w, h) = photo.format.cell;
    let src = rect.clip.source;
    for dy in 0..src.height {
        for dx in 0..src.width {
            let x = u32::from(src.x + dx) * u32::from(w) + u32::from(w / 2);
            let y = u32::from(src.y + dy) * u32::from(h);
            let sample = |offset: u32| {
                let [r, g, b, _] = pixels.get_pixel(x, y + offset).0;
                Color::Rgb(r, g, b)
            };
            let cell = &mut buffer[(rect.x + dx, rect.y + dy)];
            cell.reset();
            cell.set_char('▀')
                .set_fg(sample(u32::from(h) / 4))
                .set_bg(sample(3 * u32::from(h) / 4));
        }
    }
}

#[cfg(test)]
mod tests;
