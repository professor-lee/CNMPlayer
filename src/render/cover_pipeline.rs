//! Bounded, progressive cover preparation. All resizing and encoding runs off the UI thread.
use crate::data::config::{Config, GraphicsProtocol};
use crate::render::graphics_overlay::cover_viewport;
use crate::render::native::{Layer, Photo};
use crate::render::wake::WakeSignal;
use image::{DynamicImage, imageops::FilterType};
use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};
use ratatui_image::{
    Image,
    protocol::{Protocol, halfblocks::Halfblocks},
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};

const MAX_JOBS: usize = 2;
const CACHE_ENTRIES: usize = 32;
const CACHE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Format {
    pub protocol: GraphicsProtocol,
    pub cell: (u16, u16),
    pub tmux: bool,
}

impl Default for Format {
    fn default() -> Self {
        Self {
            protocol: GraphicsProtocol::Halfblocks,
            cell: (10, 20),
            tmux: false,
        }
    }
}

impl Format {
    pub(crate) fn from_config(config: &Config) -> Self {
        let protocol = config.cover_protocol();
        if matches!(
            protocol,
            GraphicsProtocol::Off | GraphicsProtocol::Halfblocks
        ) {
            return Self {
                protocol,
                ..Self::default()
            };
        }
        let (w, h) = config.terminal.cell;
        Self {
            protocol,
            cell: (w.max(1), h.max(1)),
            tmux: config.terminal.tmux,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CoverKey {
    pub hash: u64,
    pub width: u16,
    pub height: u16,
    pub format: Format,
}

#[derive(Debug)]
struct Surface {
    cells: Buffer,
    photo: Option<Arc<Photo>>,
}

impl Surface {
    fn bytes(&self) -> usize {
        self.cells.content.len() * std::mem::size_of::<ratatui::buffer::Cell>()
            + self.photo.as_ref().map_or(0, |photo| photo.bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoverSource {
    Tile,
    Playback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoverStatus {
    Loading,
    Preview,
    Ready,
    Failed,
    Hidden,
}

#[derive(Debug)]
struct Request {
    key: CoverKey,
    generation: u64,
    source: CoverSource,
    bytes: Arc<[u8]>,
}

#[derive(Debug)]
enum Prepared {
    Preview(Buffer),
    Finished(Option<Surface>),
}

#[derive(Debug)]
struct ResultFrame {
    key: CoverKey,
    generation: u64,
    result: Prepared,
}

#[derive(Debug)]
struct Pending {
    generation: u64,
    // Owned only by this active request; removed on completion/supersession.
    preview: Option<Buffer>,
}

#[derive(Debug)]
struct Worker {
    tx: mpsc::SyncSender<Request>,
    rx: mpsc::Receiver<ResultFrame>,
}

/// One worker per UI lifetime. Cached content identities share the current
/// geometries; old resize variants are removed after each demand preparation.
/// The LRU budget applies to inactive entries. Visible work cannot evict itself.
#[derive(Debug)]
pub(crate) struct CoverPipeline {
    wake: WakeSignal,
    worker: Option<Worker>,
    jobs: HashSet<(CoverKey, u64)>,
    pending: HashMap<CoverKey, Pending>,
    pub(crate) layer: Layer,
    frames: HashMap<CoverKey, Surface>,
    failures: HashSet<CoverKey>,
    order: VecDeque<CoverKey>,
    needed: HashSet<CoverKey>,
    generation: u64,
}

impl CoverPipeline {
    pub fn new(wake: WakeSignal) -> Self {
        Self {
            wake,
            worker: None,
            jobs: HashSet::new(),
            pending: HashMap::new(),
            layer: Layer::default(),
            frames: HashMap::new(),
            failures: HashSet::new(),
            order: VecDeque::new(),
            needed: HashSet::new(),
            generation: 0,
        }
    }

    pub(crate) fn compose(&self, buffer: &mut Buffer) {
        self.layer.compose(buffer, &self.wake);
    }

    pub fn begin_frame(&mut self) {
        self.needed.clear();
    }

    /// Layout may declare an already prepared surface without submitting work.
    pub fn observe(&mut self, key: CoverKey) -> CoverStatus {
        let status = self.status(key);
        if status != CoverStatus::Hidden && self.needed.insert(key) && status == CoverStatus::Ready
        {
            self.order.retain(|entry| *entry != key);
            self.order.push_back(key);
        }
        status
    }

    pub fn request(
        &mut self,
        key: CoverKey,
        bytes: &Arc<[u8]>,
        source: CoverSource,
    ) -> CoverStatus {
        let status = self.observe(key);
        if status != CoverStatus::Loading
            || self.jobs.len() >= MAX_JOBS
            || self.pending.contains_key(&key)
        {
            return status;
        }
        self.start_worker();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let request = Request {
            key,
            generation,
            bytes: bytes.clone(),
            source,
        };
        match self.worker.as_ref().unwrap().tx.try_send(request) {
            Ok(()) => {
                self.jobs.insert((key, generation));
                self.pending.insert(
                    key,
                    Pending {
                        generation,
                        preview: None,
                    },
                );
            }
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.failures.insert(key);
            }
        }
        self.status(key)
    }

    fn start_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let (tx, requests) = mpsc::sync_channel::<Request>(MAX_JOBS);
        let (results, rx) = mpsc::sync_channel::<ResultFrame>(MAX_JOBS * 2);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            while let Ok(request) = requests.recv() {
                let key = request.key;
                let generation = request.generation;
                let send = |result| {
                    if results
                        .send(ResultFrame {
                            key,
                            generation,
                            result,
                        })
                        .is_err()
                    {
                        return false;
                    }
                    wake.notify();
                    true
                };
                let frame = || {
                    let image = match request.source {
                        CoverSource::Playback => image::load_from_memory(&request.bytes).ok()?,
                        CoverSource::Tile => {
                            crate::render::cover_renderer::decode_tile(&request.bytes)?
                        }
                    };
                    let (x, y, w, h) = cover_viewport(image.width(), image.height(), key);
                    let image = if (w, h) == (image.width(), image.height()) {
                        image
                    } else {
                        image.crop_imm(x, y, w, h)
                    };
                    let preview = prepare_preview(&image, key);
                    if !send(Prepared::Preview(preview)) {
                        None
                    } else {
                        prepare_surface(&image, key)
                    }
                };
                if !send(Prepared::Finished(frame())) {
                    break;
                }
            }
        });
        self.worker = Some(Worker { tx, rx });
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = self.layer.poll();
        let Some(worker) = &self.worker else {
            return changed;
        };
        while let Ok(result) = worker.rx.try_recv() {
            let current = self
                .pending
                .get(&result.key)
                .is_some_and(|pending| pending.generation == result.generation);
            match result.result {
                Prepared::Preview(frame) if current => {
                    self.pending.get_mut(&result.key).unwrap().preview = Some(frame);
                    changed = true;
                }
                Prepared::Preview(_) => {}
                Prepared::Finished(frame) => {
                    self.jobs.remove(&(result.key, result.generation));
                    // Also wake a subsequent preparation when admission was full.
                    changed = true;
                    if current {
                        self.pending.remove(&result.key);
                        if let Some(frame) = frame {
                            self.frames.insert(result.key, frame);
                            self.order.retain(|key| *key != result.key);
                            self.order.push_back(result.key);
                        } else {
                            self.failures.insert(result.key);
                        }
                    }
                }
            }
        }
        changed
    }

    pub fn end_frame(&mut self) {
        // In steady state all cached entries are visible. No transient hash set
        // or LRU maintenance is needed unless a resource became inactive.
        if self.pending.is_empty()
            && self.failures.is_empty()
            && self.frames.len() == self.needed.len()
            && self.frames.keys().all(|key| self.needed.contains(key))
        {
            return;
        }
        let same_size = |key: &CoverKey| {
            self.needed.iter().any(|other| {
                other.width == key.width && other.height == key.height && other.format == key.format
            })
        };
        self.frames.retain(|key, _| same_size(key));
        self.failures.retain(same_size);
        self.pending.retain(|key, _| self.needed.contains(key));
        self.order.retain(|key| self.frames.contains_key(key));
        let mut bytes: usize = self.frames.values().map(Surface::bytes).sum();
        while self.frames.len() > CACHE_ENTRIES || bytes > CACHE_BYTES {
            let Some(index) = self.order.iter().position(|key| !self.needed.contains(key)) else {
                break;
            };
            let key = self.order.remove(index).unwrap();
            if let Some(frame) = self.frames.remove(&key) {
                bytes = bytes.saturating_sub(frame.bytes());
            }
        }
        // Failure records are small but should not grow through arbitrary covers.
        if self.failures.len() > CACHE_ENTRIES {
            self.failures.retain(|key| self.needed.contains(key));
        }
    }

    pub fn status(&self, key: CoverKey) -> CoverStatus {
        if key.width == 0 || key.height == 0 {
            CoverStatus::Hidden
        } else if self.frames.contains_key(&key) {
            CoverStatus::Ready
        } else if self.failures.contains(&key) {
            CoverStatus::Failed
        } else if self
            .pending
            .get(&key)
            .is_some_and(|pending| pending.preview.is_some())
        {
            CoverStatus::Preview
        } else {
            CoverStatus::Loading
        }
    }

    pub fn frame(&self, key: CoverKey) -> Option<&Buffer> {
        self.frames
            .get(&key)
            .map(|s| &s.cells)
            .or_else(|| self.pending.get(&key)?.preview.as_ref())
    }

    /// Move/crop prepared cells without decoding, sampling, or encoding again.
    pub fn paint(
        &self,
        target: &mut Buffer,
        area: Rect,
        clip: Rect,
        dx: i16,
        source_row: u16,
        key: CoverKey,
    ) {
        let Some(frame) = self.frame(key) else {
            return;
        };
        if let Some(photo) = self
            .frames
            .get(&key)
            .and_then(|surface| surface.photo.as_ref())
        {
            self.layer.observe(photo);
        }
        let clip = clip.intersection(target.area);
        let origin_x = i32::from(area.x) + i32::from(dx);
        let left = i32::from(clip.left()).max(origin_x);
        let right = i32::from(clip.right()).min(origin_x + i32::from(key.width));
        let bottom = clip
            .bottom()
            .min(area.bottom())
            .min(area.y.saturating_add(key.height.saturating_sub(source_row)));
        if right <= left {
            return;
        }
        let width = (right - left) as usize;
        for y in clip.top().max(area.y)..bottom {
            let src = frame.index_of((left - origin_x) as u16, source_row + (y - area.y));
            let dest = target.index_of(left as u16, y);
            target.content[dest..dest + width].clone_from_slice(&frame.content[src..src + width]);
        }
    }
}

fn prepare_preview(image: &DynamicImage, key: CoverKey) -> Buffer {
    let (width, height) = (key.width, key.height);
    let pw = u32::from(width.min(16));
    let ph = u32::from(height.min(8)) * 2;
    let pixels = image.resize_exact(pw, ph, FilterType::Triangle).into_rgb8();
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    for row in 0..height {
        let upper = u32::from(row) * 2 * ph / (u32::from(height) * 2);
        let lower = ((u32::from(row) * 2 + 1) * ph / (u32::from(height) * 2)).min(ph - 1);
        for col in 0..width {
            let px = u32::from(col) * pw / u32::from(width);
            let a = pixels.get_pixel(px, upper).0;
            let b = pixels.get_pixel(px, lower).0;
            buffer[(col, row)]
                .set_char('▀')
                .set_fg(ratatui::style::Color::Rgb(a[0], a[1], a[2]))
                .set_bg(ratatui::style::Color::Rgb(b[0], b[1], b[2]));
        }
    }
    buffer
}

fn prepare_surface(image: &DynamicImage, key: CoverKey) -> Option<Surface> {
    let (pw, ph) = key.pixels();
    // Never let a corrupt cell-size reply or extreme layout allocate a screen-sized bitmap.
    if u64::from(pw) * u64::from(ph) > 8 * 1024 * 1024 {
        return None;
    }
    let pixels = image.resize_exact(pw, ph, FilterType::Triangle);
    let area = Rect::new(0, 0, key.width, key.height);
    let mut cells = Buffer::empty(area);
    let photo = match key.format.protocol {
        GraphicsProtocol::Halfblocks => {
            // Direct constructor: Picker::halfblocks would change tmux pane options.
            let protocol = Protocol::Halfblocks(Halfblocks::new(pixels, area.as_size()).ok()?);
            Image::new(&protocol).render(area, &mut cells);
            None
        }
        GraphicsProtocol::Off => return None,
        _ => Some(Arc::new(Photo::prepare(pixels, key.format, &mut cells)?)),
    };
    Some(Surface { cells, photo })
}

impl CoverKey {
    pub(super) fn pixels(self) -> (u32, u32) {
        (
            u32::from(self.width) * u32::from(self.format.cell.0),
            u32::from(self.height) * u32::from(self.format.cell.1),
        )
    }
}

#[cfg(test)]
mod tests;
