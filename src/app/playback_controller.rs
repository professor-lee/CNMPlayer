use super::App;
use super::cache_maintenance::CacheLease;
use super::home::HOME_PRIVATE_ROAM_TILE_ID;
use super::likes::LikeMachine;
use super::player::AudioPlayer;
use super::player::AudioPlayerState;
use super::player::PreparedSource;
use super::player::is_nonempty_file;
use super::player::make_prepared_source;
use super::playlist_pagination::PlaylistPagination;
use super::roam::bound_private_roam_queue;
use super::roam::private_roam_continuation_start;
use super::roam::private_roam_restored_index;
use super::roam::private_roam_window;
use super::scrobble::ListenSession;
use super::search_controller::SearchItem;
use super::shuffle::ShuffleOrder;
use super::streaming::Origin;
use super::streaming::RetryPolicy;
use super::streaming::StreamingReader;
use super::streaming::StreamingReaderHandle;
use super::streaming::StreamingStatus;
use super::streaming::UrlSource;
use super::tracks::PlaylistTrack;
use super::tracks::PlaylistTrackKind;
use super::tracks::format_duration;
use crate::data::persistence::PersistenceKey;
use crate::data::playback_session;
use crate::lyrics::LyricLine;
use crate::status;
use crate::tmplayer::audio::pcm_tap::PcmRing;
use anyhow::Result;
use rodio::Source;
use rodio::decoder::DecoderBuilder;
use std::fs::File;
use std::io::BufReader;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

enum PrepareEvent {
    ReaderReady(StreamingReaderHandle),
    Ready(Result<PreparedPlayback, String>),
}

struct PreparedPlayback {
    source: PreparedSource,
    stream_handle: Option<StreamingReaderHandle>,
    total_duration: Option<Duration>,
    progress_rx: Option<see::sync::Receiver<(u64, u64)>>,
    cache_lease: CacheLease,
}

struct PendingPlayback {
    generation: u64,
    track: PlaybackTrack,
    rx: Receiver<PrepareEvent>,
    _task: compio::runtime::JoinHandle<()>,
    cancel: Option<StreamingReaderHandle>,
    start_paused: bool,
    /// 首连阶段（还没有读取器句柄）的后台重试标志，与 `Origin` 共享。
    retrying: Arc<AtomicBool>,
}
impl Drop for PendingPlayback {
    fn drop(&mut self) {
        if let Some(handle) = self.cancel.take() {
            handle.cancel();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PlaybackRepeatMode {
    #[default]
    Sequence,
    Shuffle,
    LoopAll,
    LoopOne,
}

impl PlaybackRepeatMode {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Sequence => Self::Shuffle,
            Self::Shuffle => Self::LoopAll,
            Self::LoopAll => Self::LoopOne,
            Self::LoopOne => Self::Sequence,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PlaybackRuntimeState {
    Playing,
    Paused,
    #[default]
    Stopped,
}

#[derive(Debug, Clone)]
pub(crate) struct PlaybackTrack {
    pub(crate) song_id: String,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) duration_ms: i64,
    pub(crate) cover_url: Option<String>,
    pub(crate) cover: Option<Arc<[u8]>>,
    pub(crate) lyrics: Option<Arc<[LyricLine]>>,
}

impl PlaybackTrack {
    pub(super) fn as_playlist_track(&self) -> PlaylistTrack {
        PlaylistTrack {
            kind: PlaylistTrackKind::Song,
            id: Some(self.song_id.clone()),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            cover_url: self.cover_url.clone(),
            duration_ms: self.duration_ms,
            duration: format_duration(self.duration_ms),
        }
    }

    pub(super) fn from_playlist_track(track: &PlaylistTrack) -> Option<Self> {
        if track.kind != PlaylistTrackKind::Song {
            return None;
        }

        let song_id = track.id.as_ref()?.trim().to_string();
        if song_id.is_empty() {
            return None;
        }

        Some(Self {
            song_id,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_ms: track.duration_ms,
            cover_url: track.cover_url.clone(),
            cover: None,
            lyrics: None,
        })
    }

    fn from_search_item(item: &SearchItem) -> Option<Self> {
        let song_id = item.song_id.as_ref()?.trim().to_string();
        if song_id.is_empty() {
            return None;
        }

        Some(Self {
            song_id,
            title: item
                .title
                .clone()
                .unwrap_or_else(|| item.left_label.clone()),
            artist: item
                .artist
                .clone()
                .unwrap_or_else(|| "Unknown Artist".to_string()),
            album: item
                .album
                .clone()
                .unwrap_or_else(|| "Unknown Album".to_string()),
            duration_ms: item.duration_ms.unwrap_or_default(),
            cover_url: item.cover_url.clone(),
            cover: None,
            lyrics: None,
        })
    }
}

fn playback_repeat_mode_key(mode: PlaybackRepeatMode) -> &'static str {
    match mode {
        PlaybackRepeatMode::Sequence => "sequence",
        PlaybackRepeatMode::Shuffle => "shuffle",
        PlaybackRepeatMode::LoopAll => "loop_all",
        PlaybackRepeatMode::LoopOne => "loop_one",
    }
}

fn playback_repeat_mode_from_key(value: &str) -> Option<PlaybackRepeatMode> {
    match value {
        "sequence" => Some(PlaybackRepeatMode::Sequence),
        "shuffle" => Some(PlaybackRepeatMode::Shuffle),
        "loop_all" => Some(PlaybackRepeatMode::LoopAll),
        "loop_one" => Some(PlaybackRepeatMode::LoopOne),
        _ => None,
    }
}

pub(super) fn map_audio_state(state: AudioPlayerState) -> PlaybackRuntimeState {
    match state {
        AudioPlayerState::Playing => PlaybackRuntimeState::Playing,
        AudioPlayerState::Paused => PlaybackRuntimeState::Paused,
        AudioPlayerState::Stopped => PlaybackRuntimeState::Stopped,
    }
}

impl App {
    pub(crate) fn playback_position(&self) -> Duration {
        if self.playback.has_pending_start() {
            Duration::ZERO
        } else {
            self.playback.audio_player.display_position()
        }
    }

    /// 是否正在后台加载跳转目标（进度条据此显示脉冲加载动画）。
    pub(crate) fn is_seeking(&self) -> bool {
        self.playback.audio_player.is_seeking()
    }

    /// 后台重试下载（首连阶段或播放中途续传）：进度条显示加载态。
    pub(crate) fn is_retrying(&self) -> bool {
        if let Some(pending) = self.playback.pending_start.as_ref() {
            return pending.retrying.load(std::sync::atomic::Ordering::SeqCst);
        }
        self.playback.audio_player.is_retrying()
    }

    pub(crate) fn playback_duration(&self) -> Duration {
        if let Some(duration) = self.playback.audio_player.duration() {
            return duration;
        }

        if let Some(track) = self.playback.now_playing.as_ref() {
            return Duration::from_millis(track.duration_ms.max(0) as u64);
        }

        Duration::from_secs(0)
    }

    /// Returns (downloaded_bytes, total_bytes) for streaming buffer progress.
    /// Returns None if not streaming or if total is unknown.
    pub(crate) fn buffer_progress(&mut self) -> Option<(u64, u64)> {
        self.playback.audio_player.recv_progress()
    }

    pub(crate) fn now_playing_artist_text(&self) -> String {
        self.playback
            .now_playing
            .as_ref()
            .map(|track| track.artist.clone())
            .unwrap_or_default()
    }

    /// 播放链路上的 PCM 抽头环句柄，经 `HostPlaybackBridge` 交给全屏页示波器。
    pub(crate) fn pcm_ring(&self) -> Arc<PcmRing> {
        self.playback.audio_player.pcm_ring()
    }

    pub(crate) fn seek_to_ratio(&mut self, ratio: f32) {
        if self.playback.now_playing.is_none() || self.playback.has_pending_start() {
            return;
        }

        let fallback_total = self
            .playback
            .now_playing
            .as_ref()
            .map(|track| Duration::from_millis(track.duration_ms.max(0) as u64));
        let _ = self
            .playback
            .audio_player
            .seek_to_ratio(ratio, fallback_total);
        self.playback.playback_state = map_audio_state(self.playback.audio_player.state());
    }

    pub(super) async fn toggle_play_pause_hotkey(&mut self) {
        self.playback.cancel_deferred_advance();
        if self.playback.has_pending_start() {
            self.playback.toggle_pending_pause();
            return;
        }
        if self.playback.now_playing.is_none() {
            status::info(
                self.lang_text("当前没有可控制的播放", "No controllable playback right now"),
            );
            return;
        }

        if self.playback.playback_state == PlaybackRuntimeState::Stopped
            && let Some(index) = self.playback.playback_index
        {
            self.play_queue_index(index).await;
            return;
        }

        self.playback.audio_player.toggle_play_pause();
        self.playback.playback_state = map_audio_state(self.playback.audio_player.state());
    }

    /// Pauses in place, including a track that is still buffering. Returns whether
    /// anything was playing.
    pub(super) fn pause_playback(&mut self) -> bool {
        self.playback.cancel_deferred_advance();
        if self.playback.has_pending_start() {
            let was_playing = self.playback.playback_state != PlaybackRuntimeState::Paused;
            self.playback.set_pending_paused(true);
            return was_playing;
        }
        if self.playback.playback_state != PlaybackRuntimeState::Playing {
            return false;
        }
        self.playback.audio_player.pause();
        self.playback.playback_state = map_audio_state(self.playback.audio_player.state());
        true
    }

    pub(super) async fn play_previous_hotkey(&mut self) {
        if self.playback.playback_queue.is_empty() {
            status::info(self.lang_text("当前播放队列为空", "Playback queue is empty"));
            return;
        }

        let current = self
            .playback
            .playback_index
            .unwrap_or(0)
            .min(self.playback.playback_queue.len() - 1);
        let target = match self.playback.playback_repeat_mode {
            PlaybackRepeatMode::Sequence => current.checked_sub(1),
            PlaybackRepeatMode::LoopAll => Some(
                (current + self.playback.playback_queue.len() - 1)
                    % self.playback.playback_queue.len(),
            ),
            PlaybackRepeatMode::LoopOne => Some(current),
            PlaybackRepeatMode::Shuffle => self
                .playback
                .shuffle
                .previous(&self.playback.playback_queue, Some(current)),
        };

        if let Some(index) = target {
            self.play_queue_index(index).await;
        }
    }

    pub(super) async fn play_next_hotkey(&mut self) {
        if self.playback.playback_queue.is_empty() {
            status::info(self.lang_text("当前播放队列为空", "Playback queue is empty"));
            return;
        }

        let current = self
            .playback
            .playback_index
            .unwrap_or(0)
            .min(self.playback.playback_queue.len() - 1);
        if matches!(
            self.playback.playback_repeat_mode,
            PlaybackRepeatMode::Sequence | PlaybackRepeatMode::LoopAll
        ) && current + 1 >= self.playback.playback_queue.len()
            && self.playback_queue_is_roam()
            && self.playback.roam_append.is_some()
        {
            self.playback.roam_advance = Some(true);
            return;
        }
        if self.defer_playlist_advance(current) {
            return;
        }
        let target = match self.playback.playback_repeat_mode {
            PlaybackRepeatMode::Sequence => {
                if current + 1 < self.playback.playback_queue.len() {
                    Some(current + 1)
                } else {
                    None
                }
            }
            PlaybackRepeatMode::LoopAll => Some((current + 1) % self.playback.playback_queue.len()),
            PlaybackRepeatMode::LoopOne => Some(current),
            PlaybackRepeatMode::Shuffle => self
                .playback
                .shuffle
                .next(&self.playback.playback_queue, Some(current)),
        };

        if let Some(index) = target {
            self.play_queue_index(index).await;
        }
    }

    pub(super) fn cycle_repeat_mode_hotkey(&mut self) {
        self.playback.cycle_repeat_mode();
        status::info(format!(
            "{}: {}",
            self.lang_text("播放模式", "Play Mode"),
            match self.playback.playback_repeat_mode {
                PlaybackRepeatMode::Sequence => self.lang_text("顺序播放", "Sequence"),
                PlaybackRepeatMode::Shuffle => self.lang_text("随机播放", "Shuffle"),
                PlaybackRepeatMode::LoopAll => self.lang_text("列表循环", "Loop All"),
                PlaybackRepeatMode::LoopOne => self.lang_text("单曲循环", "Loop One"),
            }
        ));
        self.persist_playback_memory();
    }

    /// 当前曲目 id。
    pub(super) fn current_song_id(&self) -> Option<String> {
        self.playback
            .now_playing
            .as_ref()
            .map(|track| track.song_id.clone())
    }

    pub(super) async fn tick_audio(&mut self) {
        self.tick_playback().await;
        self.observe_listen_session();
    }

    async fn tick_playback(&mut self) {
        if self.playback.audio_player.take_output_pause_request() && self.pause_playback() {
            status::info(self.lang_text(
                "音频输出设备已变化，已暂停",
                "Audio output device changed; paused",
            ));
        }
        self.tick_playlist_page_fetch();
        self.maybe_prefetch_playback_page();
        self.poll_pending_start();
        self.tick_playback_roam_append();
        if self.playback.has_pending_start() {
            return;
        }
        if let Some(announce) = self.playback.roam_advance {
            if self.playback.roam_append.is_some() {
                return;
            }
            self.playback.roam_advance = None;
            if announce {
                self.play_next_hotkey().await;
            } else {
                self.play_next_after_finish().await;
            }
            return;
        }
        if self.playback.playback_state != PlaybackRuntimeState::Stopped
            && let Some(error) = self.playback.audio_player.playback_failure()
        {
            self.playback.audio_player.stop();
            self.playback.playback_state = PlaybackRuntimeState::Stopped;
            status::error(format!(
                "{}: {error}",
                self.lang_text("播放失败", "Playback failed")
            ));
            return;
        }
        if self.playback.page_advance {
            let current = self.playback.playback_index.unwrap_or(0);
            if let Some(target) = self.page_advance_target(current) {
                self.playback.page_advance = false;
                self.play_queue_index(target).await;
            } else if !self
                .playback
                .pagination
                .as_ref()
                .is_some_and(PlaylistPagination::is_pending)
            {
                self.playback.page_advance = false;
                self.play_next_after_finish().await;
            }
            return;
        }
        let runtime = map_audio_state(self.playback.audio_player.state());

        if self.playback.playback_state == PlaybackRuntimeState::Playing
            && runtime == PlaybackRuntimeState::Stopped
        {
            if self.playback.audio_player.stream_status() == StreamingStatus::Complete
                || (self.playback.audio_player.stream_status() == StreamingStatus::Active
                    && self.playback.audio_player.stream_has_complete_body())
            {
                self.play_next_after_finish().await;
            } else {
                self.playback.audio_player.stop();
                self.playback.playback_state = PlaybackRuntimeState::Stopped;
                status::error(self.lang_text(
                    "音频解码在下载完成前结束，已停止",
                    "Audio decoder ended before the stream completed; stopped",
                ));
            }
            return;
        }

        self.playback.playback_state = runtime;
    }

    async fn play_next_after_finish(&mut self) {
        if self.playback.playback_queue.is_empty() {
            self.playback.playback_state = PlaybackRuntimeState::Stopped;
            return;
        }

        let current = self
            .playback
            .playback_index
            .unwrap_or(0)
            .min(self.playback.playback_queue.len() - 1);
        if matches!(
            self.playback.playback_repeat_mode,
            PlaybackRepeatMode::Sequence | PlaybackRepeatMode::LoopAll
        ) && current + 1 >= self.playback.playback_queue.len()
            && self.playback_queue_is_roam()
            && self.playback.roam_append.is_some()
        {
            self.playback.roam_advance = Some(false);
            return;
        }
        if self.defer_playlist_advance(current) {
            return;
        }

        // 私人漫游：队列（快照）播完后，从权威列表中当前歌曲之后继续顺序播放。
        // 队列与历史窗口可以同为 256 首但起点不同，不能用长度比较判断是否还有后续。
        if self.playback.playback_repeat_mode == PlaybackRepeatMode::Sequence
            && self.playback_queue_is_roam()
            && current + 1 >= self.playback.playback_queue.len()
            && let Some(start) = private_roam_continuation_start(
                &self.browse.private_roam.tracks,
                &self.playback.playback_queue[current],
                self.browse.private_roam.last_played_index,
            )
        {
            let queue: Vec<PlaybackTrack> = self.browse.private_roam.tracks[start..]
                .iter()
                .filter_map(PlaybackTrack::from_playlist_track)
                .collect();
            // 来源仍是漫游本身，封面沿用漫游当前封面（跟随播放歌曲）。
            let source_cover = self.browse.private_roam.cover_url.clone();
            self.replace_queue_and_play(
                queue,
                0,
                source_cover,
                Some(HOME_PRIVATE_ROAM_TILE_ID.to_string()),
                None,
            )
            .await;
            return;
        }

        let target = match self.playback.playback_repeat_mode {
            PlaybackRepeatMode::Sequence => {
                if current + 1 < self.playback.playback_queue.len() {
                    Some(current + 1)
                } else {
                    None
                }
            }
            PlaybackRepeatMode::LoopAll => Some((current + 1) % self.playback.playback_queue.len()),
            PlaybackRepeatMode::LoopOne => Some(current),
            PlaybackRepeatMode::Shuffle => self
                .playback
                .shuffle
                .next(&self.playback.playback_queue, Some(current)),
        };

        if let Some(index) = target {
            self.play_queue_index(index).await;
        } else {
            self.playback.playback_state = PlaybackRuntimeState::Stopped;
            status::info(self.lang_text("播放结束", "Playback finished"));
        }
    }

    fn defer_playlist_advance(&mut self, current: usize) -> bool {
        let loaded_exhausted = match self.playback.playback_repeat_mode {
            PlaybackRepeatMode::Sequence | PlaybackRepeatMode::LoopAll => {
                current + 1 >= self.playback.playback_queue.len()
            }
            // 随机模式先播完已加载并洗好的曲目，再加载下一页单独洗牌。
            PlaybackRepeatMode::Shuffle => self
                .playback
                .shuffle
                .round_exhausted(&self.playback.playback_queue, Some(current)),
            PlaybackRepeatMode::LoopOne => false,
        };
        if loaded_exhausted
            && let Some(pagination) = &self.playback.pagination
            && pagination.has_more()
        {
            pagination.request(self.api.clone());
            self.playback.page_advance = true;
            return true;
        }
        false
    }

    /// 等待续页时的下一首：新一页到达、出现可播的新歌才有结果。
    fn page_advance_target(&mut self, current: usize) -> Option<usize> {
        if self.playback.playback_repeat_mode != PlaybackRepeatMode::Shuffle {
            return (current + 1 < self.playback.playback_queue.len()).then_some(current + 1);
        }
        let queue = &self.playback.playback_queue;
        if self.playback.shuffle.round_exhausted(queue, Some(current)) {
            return None;
        }
        self.playback.shuffle.next(queue, Some(current))
    }

    pub(crate) async fn play_queue_index(&mut self, index: usize) {
        let Some(track) = self
            .playback
            .playback_queue
            .select(self.playback.playback_index, index)
        else {
            return;
        };
        self.playback.page_advance = false;
        self.finish_listen_session();
        self.playback.cancel_pending_start();
        self.playback.audio_player.stop();
        self.playback.playback_index = Some(index);
        self.track_private_roam_playback(&track);

        self.playback.now_playing = Some(track.clone());
        self.refresh_now_playing_like_state();
        if self.playback.playback_repeat_mode == PlaybackRepeatMode::Shuffle {
            // 点播等不经洗牌序列的切歌也要先对账，播放记忆才记下正确的历史。
            self.playback
                .shuffle
                .sync(&self.playback.playback_queue, Some(index));
        }
        self.maybe_prefetch_playback_page();
        self.cover_fetch_inflight_url = None;
        self.cover_fetch_last_attempt_at = None;
        self.maybe_schedule_now_playing_cover_fetch();
        self.lyric_fetch_inflight_song_id = None;
        self.lyric_fetch_last_attempt_at = None;
        self.maybe_schedule_now_playing_lyric_fetch();
        self.persist_playback_memory();

        let generation = self.playback.playback_generation.wrapping_add(1);
        self.playback.playback_generation = generation;
        let quality = self
            .config
            .playback_quality(self.vip_audio_unlocked)
            .as_api_level();
        let path = self
            .playback
            .audio_player
            .cached_song_path(&track.song_id, quality);
        let cache_maintenance = self.playback.audio_player.cache_maintenance();
        let cache_lease = cache_maintenance.protect(path.clone());
        let api = self.api.clone();
        let cookie = self.api.session_cookie();
        let (eq_params, pcm_ring, lufs_meter, analysis_demand) =
            self.playback.audio_player.source_context();
        let (progress_tx, progress_rx) = see::sync::channel((0, 0));
        let (tx, rx) = mpsc::channel();
        let wake = self.api.wake_signal();
        let song_id = track.song_id.clone();
        let retrying = Arc::new(AtomicBool::new(false));
        let task_retrying = retrying.clone();
        let task = compio::runtime::spawn(async move {
            let preparation = async {
                if is_nonempty_file(&path).await {
                    let cached_path = path.clone();
                    let decoded = compio::runtime::spawn_blocking(move || -> Result<_> {
                        let file = File::open(cached_path)?;
                        let builder = DecoderBuilder::new().with_byte_len(file.metadata()?.len());
                        Ok(builder.with_data(BufReader::new(file)).build()?)
                    })
                    .await;
                    if let Ok(Ok(decoder)) = decoded {
                        let total_duration = decoder.total_duration();
                        let source = make_prepared_source(
                            decoder,
                            eq_params,
                            pcm_ring,
                            lufs_meter,
                            analysis_demand,
                        );
                        return Ok(PreparedPlayback {
                            source,
                            stream_handle: None,
                            total_duration,
                            progress_rx: None,
                            cache_lease,
                        });
                    }
                    // A removed or undecodable cache entry is a cache miss,
                    // as before background preparation was introduced.
                }
                // 取直链、等响应头、正文各自限时并在后台静默重试，
                // 断线时从断点续传；不再用一个总超时把它们一起掐断。
                let http = api.http_client().clone();
                let source: UrlSource = Box::new(move || {
                    let mut api = api.clone();
                    let song_id = song_id.clone();
                    Box::pin(
                        async move { api.song_stream_url_with_quality(&song_id, quality).await },
                    )
                });
                let origin = Origin::new(http, cookie, None, source, RetryPolicy::DEFAULT)
                    .with_retrying(task_retrying);
                let reader =
                    StreamingReader::new(origin, path, progress_tx, cache_maintenance.clone())
                        .await
                        .map_err(|err| err.to_string())?;
                let stream_handle = StreamingReaderHandle::from(&reader);
                struct DecodeCancellation(Option<StreamingReaderHandle>);
                impl Drop for DecodeCancellation {
                    fn drop(&mut self) {
                        if let Some(handle) = self.0.take() {
                            handle.cancel();
                        }
                    }
                }
                let mut cancellation = DecodeCancellation(Some(stream_handle.clone()));
                let _ = tx.send(PrepareEvent::ReaderReady(stream_handle.clone()));
                wake.notify();
                let total = reader.total();
                let decoder = compio::runtime::spawn_blocking(move || {
                    DecoderBuilder::new()
                        .with_byte_len(total)
                        .with_data(BufReader::new(reader))
                        .build()
                })
                .await
                .map_err(|_| "streaming decoder task panicked".to_string())?
                .map_err(|err| err.to_string())?;
                cancellation.0 = None;
                let total_duration = decoder.total_duration();
                let source =
                    make_prepared_source(decoder, eq_params, pcm_ring, lufs_meter, analysis_demand);
                Ok(PreparedPlayback {
                    source,
                    stream_handle: Some(stream_handle),
                    total_duration,
                    progress_rx: Some(progress_rx),
                    cache_lease,
                })
            };
            let result: Result<PreparedPlayback, String> = preparation.await;
            let _ = tx.send(PrepareEvent::Ready(result));
            wake.notify();
        });

        let buffering = format!(
            "{}: {} - {}",
            self.lang_text("正在缓冲", "Buffering"),
            track.title,
            track.artist
        );
        self.playback.pending_start = Some(PendingPlayback {
            generation,
            start_paused: false,
            track,
            rx,
            _task: task,
            cancel: None,
            retrying,
        });
        self.playback.playback_state = PlaybackRuntimeState::Stopped;
        status::info(buffering);
    }

    fn poll_pending_start(&mut self) {
        let Some(mut pending) = self.playback.pending_start.take() else {
            return;
        };
        let event = match pending.rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => {
                self.playback.pending_start = Some(pending);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                status::error(self.lang_text("播放准备失败", "Playback preparation failed"));
                self.playback.playback_state = PlaybackRuntimeState::Stopped;
                return;
            }
        };
        match event {
            PrepareEvent::ReaderReady(handle) => {
                pending.cancel = Some(handle);
                self.playback.pending_start = Some(pending);
            }
            PrepareEvent::Ready(result) => {
                let current = pending.generation == self.playback.playback_generation
                    && self
                        .playback
                        .now_playing
                        .as_ref()
                        .is_some_and(|track| track.song_id == pending.track.song_id)
                    && self
                        .playback
                        .playback_index
                        .and_then(|index| self.playback.playback_queue.get(index))
                        .is_some_and(|track| track.song_id == pending.track.song_id);
                if !current {
                    drop(result);
                    return;
                }
                if result.is_ok() {
                    pending.cancel = None;
                }
                match result {
                    Ok(prepared) => {
                        if let Err(err) = self.playback.audio_player.play_prepared(
                            prepared.source,
                            prepared.stream_handle,
                            prepared.total_duration,
                            prepared.progress_rx,
                            prepared.cache_lease,
                            pending.start_paused,
                        ) {
                            self.playback.playback_state = PlaybackRuntimeState::Stopped;
                            status::error(format!(
                                "{}: {err}",
                                self.lang_text("播放失败", "Playback failed")
                            ));
                        } else {
                            self.playback.playback_state = if pending.start_paused {
                                PlaybackRuntimeState::Paused
                            } else {
                                PlaybackRuntimeState::Playing
                            };
                            status::info(format!(
                                "{}: {} - {}",
                                self.lang_text("正在播放", "Now Playing"),
                                pending.track.title,
                                pending.track.artist
                            ));
                            self.start_listen_session(&pending.track);
                        }
                    }
                    Err(err) => {
                        self.playback.playback_state = PlaybackRuntimeState::Stopped;
                        status::error(format!(
                            "{}: {err}",
                            self.lang_text("播放失败", "Playback failed")
                        ));
                    }
                }
            }
        }
    }

    async fn replace_queue_and_play(
        &mut self,
        queue: Vec<PlaybackTrack>,
        index: usize,
        source_cover_url: Option<String>,
        source_id: Option<String>,
        pagination: Option<PlaylistPagination>,
    ) {
        if queue.is_empty() {
            status::info(
                self.lang_text("当前页面没有可播放歌曲", "No playable songs on this page"),
            );
            return;
        }

        let mut queue = queue;
        let mut target = Some(index.min(queue.len() - 1));
        bound_private_roam_queue(
            &mut queue,
            &mut target,
            source_id.as_deref(),
            &mut self.playback.page_advance,
        );
        self.playback
            .replace_queue(queue, None, source_cover_url, source_id, pagination);
        let target = target.unwrap_or(0);
        self.play_queue_index(target).await;
    }

    fn build_queue_from_playlist(&self) -> (Vec<PlaybackTrack>, usize) {
        let focused = self.browse.playlist.focused_idx;
        let mut queue = Vec::new();
        let mut mapped_focus = None;

        for (idx, track) in self.browse.playlist.tracks.iter().enumerate() {
            if let Some(item) = PlaybackTrack::from_playlist_track(track) {
                if idx == focused {
                    mapped_focus = Some(queue.len());
                }
                queue.push(item);
            }
        }

        let target = mapped_focus.unwrap_or(0);
        (queue, target)
    }

    fn build_queue_from_search(&self) -> (Vec<PlaybackTrack>, usize) {
        let focused = self.search.focused_idx;
        let mut queue = Vec::new();
        let mut mapped_focus = None;

        for (idx, item) in self.search.results().iter().enumerate() {
            if let Some(track) = PlaybackTrack::from_search_item(item) {
                if idx == focused {
                    mapped_focus = Some(queue.len());
                }
                queue.push(track);
            }
        }

        let target = mapped_focus.unwrap_or(0);
        (queue, target)
    }

    pub(super) async fn play_focused_playlist_track(&mut self) {
        let Some(track) = self
            .browse
            .playlist
            .tracks
            .get(self.browse.playlist.focused_idx)
        else {
            return;
        };

        match track.kind {
            PlaylistTrackKind::Song => {
                let (queue, target) = self.build_queue_from_playlist();
                let source_cover = self.browse.playlist.cover.url.clone();
                self.replace_queue_and_play(
                    queue,
                    target,
                    source_cover,
                    self.browse.playlist.id.clone(),
                    self.browse.playlist.pagination.clone(),
                )
                .await;
            }
            PlaylistTrackKind::Album | PlaylistTrackKind::Ep | PlaylistTrackKind::Single => {
                self.open_focused_playlist_album();
            }
        }
    }

    pub(super) async fn play_focused_search_track(&mut self) {
        let (queue, target) = self.build_queue_from_search();
        // 搜索结果没有"所属列表"，交给首歌封面兜底。
        self.replace_queue_and_play(queue, target, None, None, None)
            .await;
    }

    pub(crate) fn is_now_playing_song(&self, song_id: Option<&str>) -> bool {
        match (self.playback.now_playing.as_ref(), song_id) {
            (Some(now), Some(song_id)) => now.song_id == song_id,
            _ => false,
        }
    }

    pub(crate) fn persist_playback_memory_on_exit(&self) {
        self.persist_playback_memory();
    }

    pub(super) fn clear_playback_memory(&self) {
        let _ = self
            .persistence
            .enqueue_latest(PersistenceKey::Playback, playback_session::clear);
    }

    pub(super) fn persist_playback_memory(&self) {
        if self.playback.restoring_memory
            || !self.config.playback_memory
            || self.playback.playback_queue.is_empty()
        {
            return;
        }

        let (window, current_index) = if self.playback_queue_is_roam() {
            private_roam_window(
                self.playback.playback_queue.len(),
                self.playback.playback_index,
            )
        } else {
            (
                0..self.playback.playback_queue.len(),
                self.playback.playback_index,
            )
        };
        let queue = self.playback.playback_queue[window]
            .iter()
            .map(|track| playback_session::PlaybackSessionTrack {
                song_id: track.song_id.clone(),
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                cover_url: track.cover_url.clone(),
            })
            .collect::<Vec<_>>();

        let record = playback_session::PlaybackSessionRecord {
            queue,
            current_index,
            repeat_mode: Some(
                playback_repeat_mode_key(self.playback.playback_repeat_mode).to_string(),
            ),
            source_playlist_id: self.playback.playback_queue_source_id.clone(),
            source_cover_url: self.playback.playback_queue_cover_url.clone(),
            source_cursor: self
                .playback
                .pagination
                .as_ref()
                .map(PlaylistPagination::cursor),
            shuffle: (self.playback.playback_repeat_mode == PlaybackRepeatMode::Shuffle)
                .then(|| self.playback.shuffle.snapshot()),
            updated_at: 0,
        };

        let _ = self
            .persistence
            .enqueue_latest(PersistenceKey::Playback, move || {
                playback_session::save(record)
            });
    }

    pub(super) async fn apply_playback_memory(
        &mut self,
        record: playback_session::PlaybackSessionRecord,
    ) {
        let is_roam = record.source_playlist_id.as_deref() == Some(HOME_PRIVATE_ROAM_TILE_ID);
        let window = if is_roam {
            private_roam_window(record.queue.len(), record.current_index).0
        } else {
            0..record.queue.len()
        };
        let restored_index = if is_roam {
            private_roam_restored_index(
                &record.queue,
                record.current_index.or(Some(0)),
                &window,
                |track| !track.song_id.trim().is_empty(),
            )
        } else {
            None
        };
        let queue = record
            .queue
            .into_iter()
            .skip(window.start)
            .take(window.len())
            .filter_map(|track| {
                let song_id = track.song_id.trim().to_string();
                if song_id.is_empty() {
                    return None;
                }
                Some(PlaybackTrack {
                    song_id,
                    title: track.title,
                    artist: track.artist,
                    album: track.album,
                    duration_ms: track.duration_ms,
                    cover_url: track.cover_url,
                    cover: None,
                    lyrics: None,
                })
            })
            .collect::<Vec<_>>();
        let mut queue = queue;
        let mut target = if is_roam {
            restored_index.or_else(|| (!queue.is_empty()).then_some(0))
        } else {
            Some(
                record
                    .current_index
                    .unwrap_or(0)
                    .min(queue.len().saturating_sub(1)),
            )
        };
        bound_private_roam_queue(
            &mut queue,
            &mut target,
            record.source_playlist_id.as_deref(),
            &mut self.playback.page_advance,
        );

        if queue.is_empty() {
            return;
        }

        if let Some(mode) = record
            .repeat_mode
            .as_deref()
            .and_then(playback_repeat_mode_from_key)
        {
            self.playback.playback_repeat_mode = mode;
        }

        let pagination = record
            .source_cursor
            .filter(|_| !is_roam)
            .filter(|cursor| {
                Some(cursor.source_id.as_str()) == record.source_playlist_id.as_deref()
            })
            .map(PlaylistPagination::restore);
        self.playback.restoring_memory = true;
        self.playback.replace_queue(
            queue,
            None,
            record.source_cover_url,
            record.source_playlist_id,
            pagination,
        );
        if self.playback.playback_repeat_mode == PlaybackRepeatMode::Shuffle
            && let Some(shuffle) = record.shuffle
        {
            self.playback.shuffle.restore(shuffle);
        }
        let target = target.unwrap_or(0);
        self.play_queue_index(target).await;
        self.playback.restoring_memory = false;
        if is_roam {
            self.persist_playback_memory();
        }
        status::info(self.lang_text("已恢复播放记忆", "Playback memory restored"));
    }
}

/// 播放队列与全屏元数据共用的变更序号。读取永远不扫描曲目或歌词。
/// 不提供 DerefMut：修改队列必须显式经过变更入口。
#[derive(Default)]
pub(super) struct PlaybackQueue {
    tracks: Vec<PlaybackTrack>,
    revision: u64,
    rows_revision: u64,
    cover: Option<Arc<[u8]>>,
}

impl std::ops::Deref for PlaybackQueue {
    type Target = [PlaybackTrack];

    fn deref(&self) -> &Self::Target {
        &self.tracks
    }
}

impl PlaybackQueue {
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn rows_revision(&self) -> u64 {
        self.rows_revision
    }

    fn advance_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn rows_changed(&mut self) {
        self.advance_revision();
        self.rows_revision = self.revision;
    }

    pub(super) fn replace(&mut self, tracks: Vec<PlaybackTrack>) {
        self.tracks = tracks;
        self.cover = None;
        self.rows_changed();
    }

    pub(super) fn edit(&mut self) -> &mut Vec<PlaybackTrack> {
        self.rows_changed();
        &mut self.tracks
    }

    // now_playing changes even if its queue slot has already been replaced.
    // Never expose the slot itself: changing IDs or titles must invalidate rows.
    fn metadata_slot(&mut self, index: Option<usize>, song_id: &str) -> Option<&mut PlaybackTrack> {
        self.advance_revision();
        self.tracks
            .get_mut(index?)
            .filter(|slot| slot.song_id == song_id)
    }

    pub(super) fn set_track_lyrics(
        &mut self,
        index: Option<usize>,
        song_id: &str,
        lyrics: Arc<[LyricLine]>,
    ) {
        if let Some(slot) = self.metadata_slot(index, song_id) {
            slot.lyrics = Some(lyrics);
        }
    }

    pub(super) fn set_track_cover(
        &mut self,
        index: Option<usize>,
        song_id: &str,
        bytes: Arc<[u8]>,
    ) {
        if let Some(slot) = self.metadata_slot(index, song_id) {
            slot.cover = Some(bytes);
        }
    }

    fn select(&mut self, previous: Option<usize>, index: usize) -> Option<PlaybackTrack> {
        let track = self.tracks.get(index)?.clone();
        self.advance_revision();
        // Only the active slot receives artwork. loop_cover_fetch already handles persistence.
        if let Some(old) = previous
            .filter(|&i| i != index)
            .and_then(|i| self.tracks.get_mut(i))
        {
            old.cover = None;
        }
        Some(track)
    }

    pub(super) fn cover(&self) -> Option<&Arc<[u8]>> {
        self.cover.as_ref()
    }

    pub(super) fn set_cover(&mut self, cover: Option<Arc<[u8]>>) {
        match (&self.cover, &cover) {
            (None, None) => return,
            (Some(old), Some(new)) if Arc::ptr_eq(old, new) => return,
            _ => {}
        }
        self.cover = cover;
        self.advance_revision();
    }
}

impl Extend<PlaybackTrack> for PlaybackQueue {
    fn extend<T: IntoIterator<Item = PlaybackTrack>>(&mut self, tracks: T) {
        let previous_len = self.tracks.len();
        self.tracks.extend(tracks);
        if self.tracks.len() != previous_len {
            self.rows_changed();
        }
    }
}

pub(crate) struct PlaybackController {
    pub(super) audio_player: AudioPlayer,
    pub(crate) now_playing: Option<PlaybackTrack>,
    pub(crate) now_playing_liked: bool,
    pub(super) like_machine: LikeMachine,
    pub(super) playback_queue: PlaybackQueue,
    pub(super) playback_queue_cover_url: Option<String>,
    pub(super) playback_queue_source_id: Option<String>,
    pub(super) playback_index: Option<usize>,
    pub(crate) playback_repeat_mode: PlaybackRepeatMode,
    pub(crate) playback_state: PlaybackRuntimeState,
    restoring_memory: bool,
    pub(super) pagination: Option<PlaylistPagination>,
    /// End-of-page advance waits for the shared page instead of stopping or wrapping early.
    pub(super) page_advance: bool,
    roam_advance: Option<bool>,
    pending_start: Option<PendingPlayback>,
    playback_generation: u64,
    pub(super) shuffle: ShuffleOrder,
    /// 当前歌曲的听歌上报记录；`scrobble` 关闭时为空。
    pub(super) listen: Option<ListenSession>,
    pub(super) roam_append: Option<super::owned_task::SharedTask<Vec<PlaylistTrack>>>,
}

impl PlaybackController {
    pub(super) fn new(audio_player: AudioPlayer) -> Self {
        Self {
            audio_player,
            now_playing: None,
            now_playing_liked: false,
            like_machine: LikeMachine::default(),
            playback_queue: PlaybackQueue::default(),
            playback_queue_cover_url: None,
            playback_queue_source_id: None,
            playback_index: None,
            playback_repeat_mode: PlaybackRepeatMode::Sequence,
            playback_state: PlaybackRuntimeState::Stopped,
            restoring_memory: false,
            pagination: None,
            page_advance: false,
            roam_advance: None,
            pending_start: None,
            playback_generation: 0,
            shuffle: ShuffleOrder::new(),
            listen: None,
            roam_append: None,
        }
    }

    fn cycle_repeat_mode(&mut self) {
        self.playback_repeat_mode = self.playback_repeat_mode.next();
        self.shuffle.reset();
    }

    pub(super) fn clear_like_state(&mut self) {
        self.now_playing_liked = false;
        self.like_machine.clear();
    }

    pub(super) fn has_pending_start(&self) -> bool {
        self.pending_start.is_some()
    }

    pub(super) fn cancel_deferred_advance(&mut self) {
        self.page_advance = false;
        self.roam_advance = None;
    }

    pub(super) fn set_pending_paused(&mut self, paused: bool) {
        if let Some(pending) = &mut self.pending_start {
            pending.start_paused = paused;
            self.playback_state = if paused {
                PlaybackRuntimeState::Paused
            } else {
                PlaybackRuntimeState::Stopped
            };
        }
    }

    fn toggle_pending_pause(&mut self) {
        if let Some(pending) = &self.pending_start {
            self.set_pending_paused(!pending.start_paused);
        }
    }

    pub(super) fn cancel_pending_start(&mut self) {
        self.pending_start = None;
        self.roam_advance = None;
        self.playback_generation = self.playback_generation.wrapping_add(1);
    }

    pub(super) fn clear_queue(&mut self) {
        self.cancel_pending_start();
        self.shuffle.reset();
        self.roam_append = None;
        self.playback_queue.replace(Vec::new());
        self.playback_index = None;
        self.playback_state = PlaybackRuntimeState::Stopped;
        self.playback_repeat_mode = PlaybackRepeatMode::Sequence;
        self.playback_queue_cover_url = None;
        self.playback_queue_source_id = None;
        self.restoring_memory = false;
        self.pagination = None;
        self.page_advance = false;
        // 登出等清空路径不再以旧账号身份上报。
        self.listen = None;
    }

    fn replace_queue(
        &mut self,
        queue: Vec<PlaybackTrack>,
        index: Option<usize>,
        cover_url: Option<String>,
        source_id: Option<String>,
        pagination: Option<PlaylistPagination>,
    ) {
        self.cancel_pending_start();
        self.shuffle.reset();
        self.roam_append = None;
        self.playback_queue.replace(queue);
        self.playback_index = index;
        self.playback_queue_cover_url = cover_url;
        self.playback_queue_source_id = source_id;
        self.pagination = pagination;
        self.page_advance = false;
    }
}

#[cfg(test)]
mod tests;
