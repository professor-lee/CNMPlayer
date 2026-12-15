use super::App;
use super::Page;
use super::author::AuthorFetchTask;
use super::author::AuthorState;
use super::author::fetch_author_page;
use super::download::DownloadState;
use super::owned_task::spawn_shared;
use super::playlist::PlaylistFetchSlot;
use super::playlist::PlaylistFetchTask;
use super::playlist::PlaylistPageKind;
use super::playlist::PlaylistState;
use super::playlist::fetch_album_page_from_song;
use super::tracks::artist_name_segments;
use crate::data::config::Config;
use crate::data::theme_loader::ThemeLoader;
use crate::status;
use crate::tmplayer::{DownloadIconState, HostPlaybackBridge, HostPlaybackSnapshot};
use ratatui::{Terminal, backend::Backend, buffer::Buffer};
use std::sync::Arc;

impl App {
    pub(crate) fn set_fullscreen_context(&mut self, fullscreen: bool) {
        self.fullscreen_context = fullscreen;
        self.sync_on_change();
    }

    pub(crate) fn consume_fullscreen_launch_request(&mut self) -> bool {
        std::mem::take(&mut self.launch_fullscreen_requested)
    }

    pub(crate) fn open_settings_from_fullscreen(&mut self) {
        if self.page != Page::Login {
            self.open_settings();
        }
    }

    /// 全屏页点了作者名：立即落占位作者页 + 派发后台拉取，结果由 `App::tick_author_fetch`
    /// 搬进来（宿主循环在这期间照常重绘、照常响应输入）。
    ///
    /// `index` 是显示串（`now_playing.artist`，形如 "A / B"）里的段序号：
    /// 全屏页信息区按字符位置分段命中，点谁的名字就传谁的序号。
    /// 全屏页只有显示名（ID 要靠 `song/detail` 的 `ar` 补），
    /// 本机音频 / 无播放时解析不出来，只记日志，不换页。
    pub(crate) fn open_author_page_from_fullscreen(&mut self, index: usize) {
        let Some(song_id) = self.current_song_id() else {
            status::info(self.lang_text("当前没有正在播放的歌曲", "Nothing is playing right now"));
            return;
        };

        let artist_line = self
            .playback
            .now_playing
            .as_ref()
            .map(|track| track.artist.clone())
            .unwrap_or_default();
        // 标题先显示点中的那段名字；作者 ID 解析失败时也只是把错误写进简介。
        let title = {
            let line = artist_line.trim();
            let clicked = artist_name_segments(&artist_line)
                .get(index)
                .map(|name| name.trim())
                .filter(|name| !name.is_empty())
                .unwrap_or(line);
            if clicked.is_empty() {
                self.lang_text("作者页", "Artist Page").to_string()
            } else {
                clicked.to_string()
            }
        };

        self.preserve_browse_page_for_transition(Page::Author);
        self.browse.author = AuthorState::placeholder(
            title,
            self.lang_text("正在加载作者…", "Loading artist…")
                .to_string(),
        );
        // 从全屏页进来：Esc 回首页，而不是回搜索页（那里可能不是用户来时的页面）。
        self.author_return_page = Page::Home;

        let fut = fetch_author_page(
            self.api.clone(),
            self.config.language,
            song_id,
            index,
            artist_line,
        );
        let fut: AuthorFetchTask = Box::pin(async move { Some(fut.await) });
        self.browse.author_fetch = Some(spawn_shared(fut, self.wake.clone()));
        self.open_browse_page(Page::Author);
    }

    /// 全屏页点了专辑名：立即落占位专辑页 + 派发后台拉取，结果由 `App::tick_playlist_fetch`
    /// 搬进来（宿主循环在这期间照常重绘、照常响应输入）。
    ///
    /// 与作者页同理：全屏页只有专辑显示名，ID 取 `song/detail` 的 `al.id`。
    pub(crate) fn open_album_page_from_fullscreen(&mut self) {
        let Some(song_id) = self.current_song_id() else {
            status::info(self.lang_text("当前没有正在播放的歌曲", "Nothing is playing right now"));
            return;
        };

        // 标题先显示正在播放的专辑名；解析失败时也只是把错误写进简介。
        let title = {
            let album = self
                .playback
                .now_playing
                .as_ref()
                .map(|track| track.album.trim().to_string())
                .unwrap_or_default();
            if album.is_empty() {
                self.lang_text("专辑页", "Album Page").to_string()
            } else {
                album
            }
        };

        self.browse.playlist.cancel_pagination();
        self.preserve_browse_page_for_transition(Page::Playlist);
        self.browse.playlist = PlaylistState::placeholder(
            title,
            self.lang_text("正在加载专辑…", "Loading album…")
                .to_string(),
        );
        self.playlist_section_return_snapshot = None;
        // 从全屏页进来：Esc 回首页，而不是回上一次的来源页。
        self.playlist_return_page = Page::Home;

        let fut = fetch_album_page_from_song(self.api.clone(), self.config.language, song_id);
        let fut: PlaylistFetchTask = Box::pin(async move { Some(fut.await) });
        self.downloads.page_kind = PlaylistPageKind::Album;
        self.browse.playlist_fetch = Some(PlaylistFetchSlot {
            kind: PlaylistPageKind::Album,
            future: spawn_shared(fut, self.wake.clone()),
        });
        self.open_browse_page(Page::Playlist);
    }
}

impl HostPlaybackBridge for App {
    async fn tick(&mut self) {
        self.tick_audio().await;
        self.tick_cover_fetch();
        self.tick_lyric_fetch();
        self.apply_mpris_control_events().await;
        self.sync_mpris_exposure();
        // 全屏页不跑宿主主循环，收藏的派发/收敛要在这里推进。
        self.tick_like_sync();
        self.tick_home_recommendations();
        // 下载结果与图标状态同理（全屏页也能发起下载）。
        self.tick_download();
        self.sync_analysis_demand();
        super::trim_allocator_periodically();
    }

    fn wake_signal(&self) -> crate::render::wake::WakeSignal {
        self.wake.clone()
    }

    fn image_layer(&self) -> crate::render::native::Layer {
        self.covers.pipeline.layer.clone()
    }

    fn host_snapshot<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> Result<Buffer, B::Error> {
        crate::capture_host_snapshot(terminal, self)
    }

    fn pcm_ring(&self) -> Arc<crate::tmplayer::audio::pcm_tap::PcmRing> {
        App::pcm_ring(self)
    }

    fn snapshot(&self) -> HostPlaybackSnapshot<'_> {
        let queue = &self.playback.playback_queue;
        let now = self.playback.now_playing.as_ref();
        HostPlaybackSnapshot {
            revision: queue.revision(),
            rows_revision: queue.rows_revision(),
            playlist: if now.is_some() { queue } else { &[] },
            current_index: self.playback.playback_index,
            playlist_cover: queue.cover().or_else(|| now?.cover.as_ref()),
            current_track: now,
            current_liked: self.playback.now_playing_liked,
            state: self.playback.playback_state,
            repeat_mode: self.playback.playback_repeat_mode,
            position: self.playback_position(),
            volume: self.playback.audio_player.volume(),
            seeking: self.playback.audio_player.is_seeking(),
            retrying: self.is_retrying(),
            buffered: self.playback.audio_player.buffer_ratio(),
            download: match self.current_download_state() {
                None => DownloadIconState::Hidden,
                Some(DownloadState::NotDownloaded) => DownloadIconState::NotDownloaded,
                Some(DownloadState::Downloading) => DownloadIconState::Downloading,
                Some(DownloadState::Done) => DownloadIconState::Done,
            },
        }
    }

    fn vip_audio_unlocked(&self) -> bool {
        self.vip_audio_unlocked
    }

    fn download_current(&mut self) {
        self.download_current_song();
    }

    async fn toggle_play_pause(&mut self) {
        self.toggle_play_pause_hotkey().await;
    }

    async fn play_previous(&mut self) {
        self.play_previous_hotkey().await;
    }

    async fn play_next(&mut self) {
        self.play_next_hotkey().await;
    }

    async fn play_queue_index(&mut self, index: usize) {
        App::play_queue_index(self, index).await;
    }

    fn seek_to_ratio(&mut self, ratio: f32) {
        App::seek_to_ratio(self, ratio);
    }

    fn set_volume(&mut self, volume: f32) {
        self.playback.audio_player.set_volume(volume);
    }

    fn toggle_repeat_mode(&mut self) {
        self.cycle_repeat_mode_hotkey();
    }

    async fn toggle_like_current(&mut self) {
        self.toggle_like_hotkey();
    }

    fn request_queue_page(&mut self) {
        if let Some(pagination) = &self.playback.pagination {
            pagination.request(self.api.clone());
        }
    }

    fn config_signature(&self) -> u64 {
        self.config_revision
    }

    fn config_snapshot(&self) -> Config {
        self.config.clone()
    }

    async fn apply_config_sync(&mut self, mut config: Config) {
        config.page_lyrics_pos_x = config.page_lyrics_pos_x.clamp(0.0, 1.0);
        config.page_lyrics_pos_y = config.page_lyrics_pos_y.clamp(0.0, 1.0);
        config.lyric_frame_divisor = config.lyric_frame_divisor.clamp(1, 8);
        if config.download_path != self.config.download_path
            && let Some(raw) = config.download_path.as_deref()
            && crate::app::download::validate_download_path(raw)
                .await
                .is_err()
        {
            config.download_path = self.config.download_path.clone();
            status::error(self.lang_text(
                "下载目录不可写，保留原设置",
                "Download directory is not writable; keeping previous setting",
            ));
        }
        let theme_changed = self.config.theme != config.theme;
        let memory_changed = self.config.playback_memory != config.playback_memory;
        let recommendations_changed = self.config.home_more_recommend != config.home_more_recommend;
        if theme_changed {
            let theme = ThemeLoader::load_async(&config.theme)
                .await
                .unwrap_or_default();
            self.apply_theme_immediate(theme);
        }
        self.playback
            .audio_player
            .set_eq(crate::tmplayer::app::state::EqSettings {
                bands_db: config.eq_bands_db,
            })
            .unwrap_or_else(|error| log::error!("apply EQ: {error:#}"));
        self.config = config;
        status::set_language(self.config.language);
        self.sync_on_change();
        self.refresh_download_root();
        self.persist_config();
        self.sync_mpris_exposure();
        if memory_changed {
            if self.config.playback_memory {
                self.persist_playback_memory();
            } else {
                self.clear_playback_memory();
            }
        }
        if recommendations_changed && !matches!(self.page, Page::Login | Page::Loading) {
            self.refresh_home_recommendations();
        }
    }
}
