pub mod app;
pub mod audio;
pub mod data;
pub mod render;
pub mod ui;
pub mod utils;

use crate::app::playback_controller::{PlaybackRepeatMode, PlaybackRuntimeState, PlaybackTrack};
use anyhow::Result;
use std::sync::Arc;
use std::time::Duration;

use crate::data::config::Config;
use ratatui::buffer::Buffer;
use ratatui::{Terminal, backend::Backend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenExit {
    QuitApplication,
    BackToHost,
    BackToHostOpenSettings,
    /// 全屏页里点了作者名：宿主退出后打开该作者页（附带显示串里的段序号）。
    BackToHostOpenAuthor(usize),
    /// 全屏页里点了专辑名：宿主退出后打开该专辑页。
    BackToHostOpenAlbum,
}

/// Borrowed only for synchronous UI updates, never across a host tick.
#[derive(Debug, Default)]
pub struct HostPlaybackSnapshot<'a> {
    pub revision: u64,
    pub rows_revision: u64,
    pub playlist: &'a [PlaybackTrack],
    pub current_index: Option<usize>,
    pub playlist_cover: Option<&'a Arc<[u8]>>,
    pub current_track: Option<&'a PlaybackTrack>,
    pub current_liked: bool,
    pub state: PlaybackRuntimeState,
    pub repeat_mode: PlaybackRepeatMode,
    pub position: Duration,
    pub volume: f32,
    pub seeking: bool,
    /// 宿主正在后台重试下载：未播放区域显示加载态。
    pub retrying: bool,
    /// 已缓冲比例（0..=1）；None = 非流式或总长未知。
    pub buffered: Option<f32>,
    /// 信息区下载图标状态（宿主每帧同步；`Hidden` = 不显示）。
    pub download: DownloadIconState,
}

/// 信息区下载图标的状态。
///
/// `Hidden`：下载不可用（宿主没有可写目录）或没有播放中的歌曲——图标整格不画、不可点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadIconState {
    #[default]
    Hidden,
    NotDownloaded,
    Downloading,
    Done,
}

pub trait HostPlaybackBridge {
    async fn tick(&mut self);
    fn wake_signal(&self) -> crate::render::wake::WakeSignal;
    fn image_layer(&self) -> crate::render::native::Layer;
    /// 宿主播放链路上的 PCM 抽头环，示波器由此取真实波形。
    fn pcm_ring(&self) -> Arc<crate::tmplayer::audio::pcm_tap::PcmRing>;
    fn snapshot(&self) -> HostPlaybackSnapshot<'_>;
    /// Prepare the current Host view offscreen, with no terminal submission.
    fn host_snapshot<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> std::result::Result<Buffer, B::Error>;
    /// Monotonic host configuration revision; fullscreen only snapshots when it changes.
    fn config_signature(&self) -> u64;
    fn config_snapshot(&self) -> Config;
    /// Submit settings to the host; accepted values are read back with `config_snapshot`.
    async fn apply_config_sync(&mut self, config: Config);
    /// Runtime entitlement is intentionally not persisted in fullscreen's Config mirror.
    fn vip_audio_unlocked(&self) -> bool;
    async fn toggle_play_pause(&mut self);
    async fn play_previous(&mut self);
    async fn play_next(&mut self);
    async fn play_queue_index(&mut self, index: usize);
    fn request_queue_page(&mut self);
    fn seek_to_ratio(&mut self, ratio: f32);
    fn set_volume(&mut self, volume: f32);
    fn toggle_repeat_mode(&mut self);
    async fn toggle_like_current(&mut self);
    /// 全屏页发起/取消「下载当前播放歌曲」。
    fn download_current(&mut self);
}

pub async fn run_fullscreen<B: Backend>(
    terminal: &mut Terminal<B>,
    host_snapshot: Buffer,
    host_bridge: &mut impl HostPlaybackBridge,
) -> Result<FullscreenExit>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let config = host_bridge.config_snapshot();
    let language = config.language;
    let theme = crate::data::theme_loader::ThemeLoader::load_async(&config.theme)
        .await
        .unwrap_or_default();

    let mut app = app::state::AppState::new(config, theme, language);
    app.eq.bands_db = app.config.eq_bands_db;
    app.refresh_download_root();

    app::event_loop::run(terminal, &mut app, host_snapshot, host_bridge).await
}
