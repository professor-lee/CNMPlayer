use super::cache_maintenance::{CacheLease, CacheMaintenance, cleanup_orphan_streaming_temps};
use super::streaming::StreamingReaderHandle;
use super::streaming::StreamingStatus;
use crate::STORAGE;
use crate::data::config::Config;
use crate::render::wake::WakeSignal;
use crate::tmplayer::app::state::EQ_BANDS;
use crate::tmplayer::app::state::EQ_FREQS_HZ;
use crate::tmplayer::app::state::EqSettings;
use crate::tmplayer::audio::lufs_meter::LufsMeter;
use crate::tmplayer::audio::pcm_tap::AnalysisDemand;
use crate::tmplayer::audio::pcm_tap::PcmRing;
use crate::tmplayer::audio::pcm_tap::PcmTap;
use anyhow::Result;
use parking_lot::Condvar;
use parking_lot::Mutex;
use rodio::DeviceSinkBuilder;
use rodio::DeviceSinkError;
use rodio::MixerDeviceSink;
#[cfg(not(target_os = "macos"))]
use rodio::MixerDeviceSink as OutputSink;
// macOS：设备流可能被系统停掉，Player 接在可以换设备流的常驻混音器上，见 macos/audio_output.rs。
#[cfg(target_os = "macos")]
use crate::mac::audio_output::OutputSink;
use rodio::Player;
use rodio::Source;
use rodio::cpal::Error;
use rodio::cpal::ErrorKind;
use rodio::cpal::HostId;
use rodio::cpal::traits::HostTrait;
use rodio::source::SeekError;
use see::sync::Receiver;
use std::fs;
use std::num::NonZero;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;
pub(super) struct AudioPlayer {
    _device_sink: OutputSink,
    player: Arc<Player>,
    output: Arc<OutputEvents>,
    cache_dir: PathBuf,
    total_duration: Option<Duration>,
    eq_params: Arc<EqParams>,
    progress_rx: Option<Receiver<(u64, u64)>>,
    seek_worker: SeekWorker,
    stream_handle: Option<StreamingReaderHandle>,
    cache_maintenance: CacheMaintenance,
    cache_lease: Option<CacheLease>,
    /// PCM 时域抽头：`EqSource` 逐样本写入，全屏页示波器读取。
    /// 环的寿命长于单个 `EqSource`，故切歌与跳转时必须显式重置。
    pcm_ring: Arc<PcmRing>,
    /// 400ms Momentary LUFS 计量器；`EqSource` 按批写入，小窗口窄窗读取。
    lufs_meter: Arc<LufsMeter>,
    analysis_demand: Arc<AnalysisDemand>,
    /// `stop()` 之后旧 `Player` 的位置不再代表任何曲目：rodio 只在源被轮询时
    /// 刷新/归零位置，源已结束或阻塞在下载上时会永远停在旧值。下一次
    /// `clear_and_play` 换上新 `Player` 前，对外一律报 0。
    stopped: bool,
}

pub(super) struct PreparedSource {
    source: Box<dyn Source<Item = f32> + Send + 'static>,
}

pub(super) fn make_prepared_source<S>(
    decoder: S,
    eq_params: Arc<EqParams>,
    pcm_ring: Arc<PcmRing>,
    lufs_meter: Arc<LufsMeter>,
    analysis_demand: Arc<AnalysisDemand>,
) -> PreparedSource
where
    S: Source<Item = f32> + Send + 'static,
{
    let source = EqSource::new(decoder, eq_params, pcm_ring, lufs_meter, analysis_demand);
    PreparedSource {
        source: Box::new(source),
    }
}

#[derive(Default)]
struct SeekState {
    /// 跳转代数：用于丢弃过期的后台 seek 完成通知。
    generation: u64,
    /// 最新的、尚未开始执行的目标；worker 每次只取一个，合并中间请求。
    pending: Option<SeekRequest>,
    /// UI 显示的最新目标，覆盖 worker 当前实际执行的位置。
    pending_target: Option<Duration>,
    /// 当前是否有一个不可抢占的阻塞 seek。
    in_flight: bool,
    shutdown: bool,
}

struct SeekRequest {
    generation: u64,
    target: Duration,
    player: Arc<Player>,
}

struct SeekWorker {
    state: Arc<Mutex<SeekState>>,
    wake: Arc<Condvar>,
    handle: Option<JoinHandle<()>>,
}

impl SeekWorker {
    fn new(state: Arc<Mutex<SeekState>>) -> Self {
        Self::with_executor(state, |player, target| {
            let _ = player.try_seek(target);
        })
    }

    fn with_executor(
        state: Arc<Mutex<SeekState>>,
        execute: impl Fn(Arc<Player>, Duration) + Send + 'static,
    ) -> Self {
        let wake = Arc::new(Condvar::new());
        let worker_state = state.clone();
        let worker_wake = wake.clone();
        let handle = std::thread::spawn(move || {
            loop {
                let request = {
                    let mut state = worker_state.lock();
                    loop {
                        if state.shutdown {
                            return;
                        }
                        let Some(request) = state.pending.take() else {
                            worker_wake.wait(&mut state);
                            continue;
                        };
                        // Admission is checked while holding the state lock. A stop,
                        // track change, or rebuild can therefore invalidate a queued
                        // request before this worker reaches rodio.
                        if request.generation != state.generation {
                            continue;
                        }
                        state.in_flight = true;
                        break request;
                    }
                };

                // This call may block inside rodio/StreamingReader and cannot be
                // preempted. The single worker is the fixed one-wait boundary.
                execute(request.player, request.target);

                let mut state = worker_state.lock();
                state.in_flight = false;
                if state.generation == request.generation && state.pending.is_none() {
                    state.pending_target = None;
                }
                worker_wake.notify_one();
            }
        });

        Self {
            state,
            wake,
            handle: Some(handle),
        }
    }

    fn submit(&self, player: Arc<Player>, target: Duration) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        state.pending_target = Some(target);
        state.pending = Some(SeekRequest {
            generation,
            target,
            player,
        });
        self.wake.notify_one();
    }

    fn invalidate(&self) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.pending = None;
        state.pending_target = None;
        self.wake.notify_one();
    }

    fn shutdown(&mut self) {
        {
            let mut state = self.state.lock();
            state.shutdown = true;
            state.generation = state.generation.wrapping_add(1);
            state.pending = None;
            state.pending_target = None;
            self.wake.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AudioPlayerState {
    Playing,
    Paused,
    Stopped,
}

/// Output-stream events reported by CPAL, read by the UI tick.
struct OutputEvents {
    /// A stream failure that requires stopping and rebuilding the sink.
    failure: Mutex<Option<Error>>,
    /// The output route changed or vanished while the stream stayed alive.
    pause_requested: AtomicBool,
    /// macOS：系统已无输出设备，cpal 停掉了当前设备流，恢复播放前要换一条新流。
    #[cfg(target_os = "macos")]
    loss: crate::mac::audio_output::OutputLoss,
    wake: WakeSignal,
}

impl OutputEvents {
    fn new(wake: WakeSignal) -> Self {
        Self {
            failure: Mutex::new(None),
            pause_requested: AtomicBool::new(false),
            #[cfg(target_os = "macos")]
            loss: Default::default(),
            wake,
        }
    }

    fn request_pause(&self) {
        self.pause_requested.store(true, Ordering::Release);
        self.wake.notify();
    }
}

fn error_cb(output: Arc<OutputEvents>, host: HostId) -> impl Fn(Error) {
    // HostId::PipeWire 只在 Linux 上存在；macOS 的设备丢失见下面单独的分支，
    // 其它平台按普通故障重建输出。
    #[cfg(not(target_os = "linux"))]
    let _ = host;
    move |e| match e.kind() {
        // The stream is still alive. Pause so playback does not jump to another
        // device, and keep the source so the position survives.
        ErrorKind::DeviceChanged => output.request_pause(),
        // PipeWire reports this when the default output disappears; the same stream
        // relinks once an output returns. On ALSA the stream worker exits instead.
        #[cfg(target_os = "linux")]
        ErrorKind::DeviceNotAvailable if host == HostId::PipeWire => output.request_pause(),
        // CoreAudio 在系统已无默认输出时停掉这条流（不会自己恢复），同样按暂停处理，
        // 恢复播放时由 `reattach_lost_output` 换上新流。
        #[cfg(target_os = "macos")]
        ErrorKind::DeviceNotAvailable => {
            output.loss.mark_lost();
            output.request_pause();
        }
        // Xrun arrives on the realtime audio thread and the backend recovers by
        // itself; no locking or file I/O here.
        ErrorKind::Xrun => {}
        ErrorKind::BackendError | ErrorKind::RealtimeDenied => {
            log::warn!("audio output warning: {e}");
        }
        _ => {
            *output.failure.lock() = Some(e);
            output.wake.notify();
        }
    }
}

fn open_device_sink(output: Arc<OutputEvents>) -> Result<MixerDeviceSink> {
    // macOS：新流接管前先清掉「已失效」标记（打开期间设备又消失时由新流的回调重新置位），
    // 打不开时恢复原状，让空转线程继续代拉样本。
    #[cfg(target_os = "macos")]
    let loss = output.loss.clone();
    #[cfg(target_os = "macos")]
    let was_lost = loss.restore();
    let host = rodio::cpal::default_host();
    let sink = host
        .default_output_device()
        .ok_or(DeviceSinkError::NoDevice)
        .and_then(|device| {
            let builder = DeviceSinkBuilder::from_device(device)?;
            // rodio 固定请求 2048 帧缓冲，蓝牙耳机等设备的上限可能更低（如 15..=960），
            // CoreAudio 会直接拒绝建流；macOS 改用设备自己的缓冲大小。
            #[cfg(target_os = "macos")]
            let builder = builder.with_buffer_size(rodio::cpal::BufferSize::Default);
            builder
                .with_error_callback(error_cb(output, host.id()))
                .open_stream()
        });
    #[cfg(target_os = "macos")]
    if was_lost && sink.is_err() {
        loss.mark_lost();
    }
    Ok(sink?)
}

fn build_player(output: Arc<OutputEvents>) -> Result<(Player, OutputSink)> {
    #[cfg(target_os = "macos")]
    let loss = output.loss.clone();
    let sink = open_device_sink(output)?;
    #[cfg(target_os = "macos")]
    let sink = OutputSink::new(sink, loss);
    let player = Player::connect_new(sink.mixer());
    Ok((player, sink))
}

impl AudioPlayer {
    fn rebuild_on_error(&mut self) -> Result<()> {
        if self.output.failure.lock().is_some() {
            // Never let a queued seek target survive replacing the Player.
            self.seek_worker.invalidate();
            let (player, sink) = build_player(self.output.clone())?;
            let volume = self.player.volume();
            self.player.stop();
            let new_player = Arc::new(player);
            new_player.set_volume(volume);
            self._device_sink = sink;
            self.player = new_player;
            *self.output.failure.lock() = None;
        }
        Ok(())
    }

    /// macOS：系统一度没有任何输出设备时 cpal 停掉了设备流，恢复播放前换一条新流；
    /// 曲目与位置都在 `Player` 里，不受影响。仍然没有可用设备时返回错误，调用方保持暂停。
    #[cfg(target_os = "macos")]
    fn reattach_lost_output(&mut self) -> Result<()> {
        use anyhow::Context;

        if !self.output.loss.is_lost() {
            return Ok(());
        }
        let sink = open_device_sink(self.output.clone()).context(crate::status::localized(
            "没有可用的音频输出设备",
            "No audio output device available",
        ))?;
        self._device_sink.reattach(sink);
        Ok(())
    }

    fn clear_and_play(
        &mut self,
        src: impl Source + Send + 'static,
        start_paused: bool,
    ) -> Result<()> {
        // Invalidate before stopping/appending: an old worker completion must not
        // consume a new track's intent, and queued work must be admitted again.
        self.seek_worker.invalidate();
        self.rebuild_on_error()?;
        #[cfg(target_os = "macos")]
        if !start_paused {
            self.reattach_lost_output()?;
        }
        // 切歌前先取消旧流：音频线程可能正阻塞在旧 StreamingReader 的
        // read/seek 等待上，取消后立即释放，append 内部的 sleep_until_end
        // 才不会与下载互相等待形成死锁。
        if let Some(handle) = self.stream_handle.take() {
            handle.cancel();
        }
        if let Some(lease) = self.cache_lease.take() {
            drop(lease);
        }
        let old_player = self.player.clone();
        let volume = old_player.volume();
        old_player.stop();
        // Every track owns a distinct rodio queue. A request already admitted
        // against old_player can finish there, but can never seek the new source.
        let new_player = Arc::new(Player::connect_new(self._device_sink.mixer()));
        new_player.set_volume(volume);
        if start_paused {
            new_player.pause();
        }
        self.player = new_player;
        self.stopped = false;
        // 环内还是上一首的样本；不清掉的话示波器会先画一段前一首的波形。
        self.pcm_ring.reset();
        self.player.append(src);
        if !start_paused {
            self.player.play();
        }
        Ok(())
    }

    pub(super) fn new(
        config: &Config,
        cache_maintenance: CacheMaintenance,
        wake: WakeSignal,
    ) -> Result<Self> {
        let output = Arc::new(OutputEvents::new(wake));
        let (player, sink) = build_player(output.clone())?;
        let cache_root = resolve_cache_root(config);
        let cache_dir = cache_root.join("audio");
        let eq = EqSettings {
            bands_db: config.eq_bands_db,
        };
        let eq_params = Arc::new(EqParams::new());
        eq_params.set_from(eq.clamp());

        let startup_dir = cache_dir.clone();
        let maintenance = cache_maintenance.clone();
        let clean_on_startup = config.cache.clean_on_startup;
        compio::runtime::spawn_blocking(move || {
            let _ = fs::create_dir_all(&startup_dir);
            let _ = cleanup_orphan_streaming_temps(&startup_dir);
            if clean_on_startup {
                maintenance.request(startup_dir);
            }
        })
        .detach();

        let seek_state = Arc::new(Mutex::new(SeekState::default()));
        let seek_worker = SeekWorker::new(seek_state);
        let player = Self {
            _device_sink: sink,
            player: Arc::new(player),
            output,
            cache_dir,
            total_duration: None,
            eq_params,
            progress_rx: None,
            seek_worker,
            stream_handle: None,
            pcm_ring: Arc::new(PcmRing::new()),
            cache_maintenance,
            cache_lease: None,
            lufs_meter: Arc::new(LufsMeter::new()),
            analysis_demand: Arc::new(AnalysisDemand::new()),
            stopped: false,
        };

        Ok(player)
    }

    pub(super) fn cached_song_path(&self, song_id: &str, quality_level: &str) -> PathBuf {
        let quality = sanitize_cache_key(quality_level);
        let name = format!("{song_id}__{quality}.audio");
        self.cache_dir.join(name)
    }

    /// 共享 PCM 抽头环的句柄，供全屏页示波器读取真实波形。
    pub(super) fn pcm_ring(&self) -> Arc<PcmRing> {
        self.pcm_ring.clone()
    }

    pub(super) fn lufs_meter(&self) -> Arc<LufsMeter> {
        self.lufs_meter.clone()
    }

    pub(super) fn set_analysis(&self, pcm: bool, lufs: bool) {
        let (pcm_changed, lufs_changed) = self.analysis_demand.set(pcm, lufs);
        // Invalidate displays immediately, even when a paused source cannot poll demand.
        if pcm_changed {
            self.pcm_ring.reset();
        }
        if lufs_changed {
            self.lufs_meter.reset();
        }
    }

    pub(super) fn play_prepared(
        &mut self,
        source: PreparedSource,
        stream_handle: Option<StreamingReaderHandle>,
        total_duration: Option<Duration>,
        progress_rx: Option<Receiver<(u64, u64)>>,
        cache_lease: CacheLease,
        start_paused: bool,
    ) -> Result<()> {
        let PreparedSource { source } = source;
        self.clear_and_play(source, start_paused)?;
        self.stream_handle = stream_handle;
        self.total_duration = total_duration;
        self.progress_rx = progress_rx;
        self.cache_lease = Some(cache_lease);
        Ok(())
    }

    pub(super) fn cache_maintenance(&self) -> CacheMaintenance {
        self.cache_maintenance.clone()
    }

    pub(super) fn source_context(
        &self,
    ) -> (
        Arc<EqParams>,
        Arc<PcmRing>,
        Arc<LufsMeter>,
        Arc<AnalysisDemand>,
    ) {
        (
            self.eq_params.clone(),
            self.pcm_ring.clone(),
            self.lufs_meter.clone(),
            self.analysis_demand.clone(),
        )
    }

    pub(super) fn stream_status(&self) -> StreamingStatus {
        self.stream_handle
            .as_ref()
            .map(StreamingReaderHandle::status)
            .unwrap_or(StreamingStatus::Complete)
    }

    pub(super) fn stream_has_complete_body(&self) -> bool {
        match self.stream_handle.as_ref() {
            Some(handle) => handle.has_complete_body(),
            None => true,
        }
    }

    pub(super) fn playback_failure(&self) -> Option<String> {
        let mut failures = Vec::new();
        if let Some(error) = self.output.failure.lock().as_ref() {
            failures.push(error.to_string());
        }
        if let Some(handle) = self.stream_handle.as_ref()
            && let Some(message) = handle.error_message()
        {
            failures.push(message);
        }
        (!failures.is_empty()).then(|| failures.join("; "))
    }

    pub(super) fn set_eq(&mut self, eq: EqSettings) -> Result<()> {
        self.eq_params.set_from(eq.clamp());
        Ok(())
    }

    pub(super) fn toggle_play_pause(&mut self) {
        if self.player.empty() {
            return;
        }

        if self.player.is_paused() {
            #[cfg(target_os = "macos")]
            if let Err(err) = self.reattach_lost_output() {
                crate::status::error(format!("{err:#}"));
                return;
            }
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    /// Consumes a pause request raised by an output route change.
    pub(super) fn take_output_pause_request(&self) -> bool {
        self.output.pause_requested.swap(false, Ordering::AcqRel)
    }

    /// Pauses the current track in place; the source and position are kept.
    pub(super) fn pause(&mut self) {
        if !self.player.empty() {
            self.player.pause();
        }
    }

    pub(super) fn state(&self) -> AudioPlayerState {
        if self.player.empty() {
            return AudioPlayerState::Stopped;
        }

        if self.player.is_paused() {
            AudioPlayerState::Paused
        } else {
            AudioPlayerState::Playing
        }
    }

    pub(super) fn stop(&mut self) {
        if let Some(handle) = self.stream_handle.take() {
            handle.cancel();
        }
        // Cancel wakes a reader blocked inside the one in-flight seek; invalidate
        // also drops any latest target waiting behind it.
        self.seek_worker.invalidate();
        if let Some(lease) = self.cache_lease.take() {
            drop(lease);
        }
        self.player.stop();
        self.stopped = true;
        // 这里刻意不清 PCM 环：停止后示波器要靠这段残留把波形缓动收回中线。
        // 换歌不会漏看上一首——所有播放入口都经 clear_and_play，那里会清。
        self.progress_rx = None;
        self.total_duration = None;
    }

    pub(super) fn set_volume(&mut self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        self.player.set_volume(volume);
    }

    pub(super) fn volume(&self) -> f32 {
        self.player.volume()
    }

    pub(super) fn duration(&self) -> Option<Duration> {
        self.total_duration
    }

    /// Returns the latest buffered progress (downloaded, total).
    /// Uses watch channel which caches the latest value.
    pub(super) fn recv_progress(&mut self) -> Option<(u64, u64)> {
        self.progress_rx.as_mut().map(|rx| *rx.borrow())
    }

    /// 已缓冲比例（0..=1）；非流式或总长未知时为 None。只读，供 `&self` 的快照使用。
    pub(super) fn buffer_ratio(&self) -> Option<f32> {
        self.progress_rx.as_ref().and_then(|rx| {
            let (downloaded, total) = *rx.borrow();
            (total > 0).then(|| (downloaded as f32 / total as f32).clamp(0.0, 1.0))
        })
    }

    pub(super) fn seek_to_ratio(
        &mut self,
        ratio: f32,
        fallback_total: Option<Duration>,
    ) -> Result<()> {
        let Some(total) = self.total_duration.or(fallback_total) else {
            return Ok(());
        };

        let target = Duration::from_secs_f32(total.as_secs_f32() * ratio.clamp(0.0, 1.0));
        // Admission and latest-target replacement happen under the worker state
        // lock. The UI returns immediately; no rodio mutex is touched here.
        self.seek_worker.submit(self.player.clone(), target);
        Ok(())
    }

    /// 是否正在后台加载跳转目标（UI 据此显示加载动画）。
    pub(super) fn is_seeking(&self) -> bool {
        // An invalidated old request may remain blocked until stream cancellation
        // wakes it; it must not keep the new track's UI in a loading state.
        self.seek_worker.state.lock().pending_target.is_some()
    }

    /// 下载正在后台重试（断线重连、换直链）：进度条据此显示加载态。
    pub(super) fn is_retrying(&self) -> bool {
        self.stream_handle
            .as_ref()
            .is_some_and(StreamingReaderHandle::is_retrying)
    }

    /// 用于界面显示的播放位置：后台加载期间直接显示跳转目标。
    pub(super) fn display_position(&self) -> Duration {
        if self.stopped {
            return Duration::ZERO;
        }
        self.seek_worker
            .state
            .lock()
            .pending_target
            .unwrap_or_else(|| self.player.get_pos())
    }

    pub(super) fn position(&self) -> Duration {
        if self.stopped {
            return Duration::ZERO;
        }
        self.player.get_pos()
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // Wake a StreamingReader and stop the current queue before joining the
        // sole worker. An uninterruptible seek remains a fixed one-wait boundary.
        if let Some(handle) = &self.stream_handle {
            handle.cancel();
        }
        self.player.stop();
        self.seek_worker.shutdown();
    }
}

pub(super) struct EqParams {
    bands_db_x10: Mutex<[i32; EQ_BANDS]>,
    revision: AtomicU64,
}

impl EqParams {
    fn new() -> Self {
        Self {
            bands_db_x10: Mutex::new([0; EQ_BANDS]),
            revision: AtomicU64::new(0),
        }
    }

    fn set_from(&self, eq: EqSettings) {
        let next = eq
            .clamp()
            .bands_db
            .map(|value| (value * 10.0).round() as i32);
        let mut bands = self.bands_db_x10.lock();
        if *bands != next {
            *bands = next;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };
}

#[derive(Default, Clone, Copy)]
struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

fn biquad_peaking(fs: f32, f0: f32, q: f32, gain_db: f32) -> BiquadCoeffs {
    let fs = if fs > 0.0 { fs } else { 44100.0 };
    let f0 = f0.clamp(10.0, fs * 0.45);
    let q = q.max(0.001);

    let a = 10.0_f32.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f32::consts::PI * (f0 / fs);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * q);

    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos_w0;
    let b2 = 1.0 - alpha * a;
    let a0 = 1.0 + alpha / a;
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha / a;

    BiquadCoeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

fn biquad_process(coeffs: &BiquadCoeffs, state: &mut BiquadState, input: f32) -> f32 {
    let output = coeffs.b0 * input + coeffs.b1 * state.x1 + coeffs.b2 * state.x2
        - coeffs.a1 * state.y1
        - coeffs.a2 * state.y2;
    state.x2 = state.x1;
    state.x1 = input;
    state.y2 = state.y1;
    state.y1 = output;
    output
}

struct EqSource<S>
where
    S: Source<Item = f32>,
{
    inner: S,
    channels: NonZero<u16>,
    channel: usize,
    params: Arc<EqParams>,
    revision: u64,
    eq_active: bool,
    tap_active: bool,
    coeffs: [BiquadCoeffs; EQ_BANDS],
    states: Vec<BiquadState>,
    tap: PcmTap,
}

impl<S> EqSource<S>
where
    S: Source<Item = f32>,
{
    fn new(
        inner: S,
        params: Arc<EqParams>,
        pcm_ring: Arc<PcmRing>,
        lufs_meter: Arc<LufsMeter>,
        analysis_demand: Arc<AnalysisDemand>,
    ) -> Self {
        let channels = inner.channels();
        let sample_rate = inner.sample_rate().get();
        let bands = params.bands_db_x10.lock();
        let revision = params.revision.load(Ordering::Acquire);
        let eq_active = bands.iter().any(|&gain| gain != 0);
        let coeffs = std::array::from_fn(|band| {
            if eq_active {
                biquad_peaking(
                    sample_rate as f32,
                    EQ_FREQS_HZ[band],
                    1.0,
                    bands[band] as f32 / 10.0,
                )
            } else {
                BiquadCoeffs::IDENTITY
            }
        });
        drop(bands);
        let states = vec![BiquadState::default(); (channels.get() as usize) * EQ_BANDS];

        Self {
            inner,
            channels,
            channel: 0,
            params,
            revision,
            eq_active,
            tap_active: false,
            coeffs,
            states,
            tap: PcmTap::new(
                pcm_ring,
                channels.get() as usize,
                sample_rate,
                Some(lufs_meter),
                analysis_demand,
            ),
        }
    }

    fn refresh_eq(&mut self) {
        if self.params.revision.load(Ordering::Acquire) == self.revision {
            return;
        }
        // The UI may be publishing a new curve. Never wait on the audio thread;
        // retry at the next complete frame instead of reading a mixed curve.
        let Some(bands) = self.params.bands_db_x10.try_lock() else {
            return;
        };
        self.revision = self.params.revision.load(Ordering::Acquire);
        let active = bands.iter().any(|&gain| gain != 0);
        if active != self.eq_active {
            self.states.fill(BiquadState::default());
        }
        self.eq_active = active;
        if active {
            let rate = self.inner.sample_rate().get() as f32;
            self.coeffs = std::array::from_fn(|band| {
                biquad_peaking(rate, EQ_FREQS_HZ[band], 1.0, bands[band] as f32 / 10.0)
            });
        }
    }
}

impl<S> Iterator for EqSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.channel == 0 {
            self.refresh_eq();
            self.tap_active = self.tap.needs_samples();
        }
        let input = self.inner.next()?;
        let channel = self.channel;
        self.channel += 1;
        if self.channel == self.channels.get() as usize {
            self.channel = 0;
        }
        if !self.eq_active && !self.tap_active {
            return Some(input);
        }
        let mut output = input;
        if self.eq_active {
            for band in 0..EQ_BANDS {
                let state_idx = channel * EQ_BANDS + band;
                output = biquad_process(&self.coeffs[band], &mut self.states[state_idx], output);
            }
        }
        // Analysis still observes post-EQ, pre-volume PCM when EQ itself is bypassed.
        if self.tap_active {
            self.tap.push_sample(channel, output);
        }
        Some(output)
    }
}

impl<S> Source for EqSource<S>
where
    S: Source<Item = f32>,
{
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> NonZero<u16> {
        self.inner.channels()
    }

    fn sample_rate(&self) -> NonZero<u32> {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), SeekError> {
        for state in &mut self.states {
            *state = BiquadState::default();
        }
        // 环里是跳转前那一段的样本，留着会让示波器先闪一下旧波形。
        self.tap.reset();
        self.inner.try_seek(pos)
    }
}

pub(super) async fn is_nonempty_file(path: &Path) -> bool {
    compio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn sanitize_cache_key(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == '_' {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "exhigh".to_string()
    } else {
        out
    }
}

pub(super) fn resolve_cache_root(config: &Config) -> PathBuf {
    if let Some(custom) = config
        .cache
        .path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return PathBuf::from(custom);
    }

    STORAGE.cache.clone()
}

#[cfg(all(test, target_os = "linux"))]
mod error_callback_tests;

#[cfg(test)]
mod seek_worker_tests;

#[cfg(test)]
mod eq_source_tests;
