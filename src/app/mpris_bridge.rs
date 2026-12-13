use super::playback_controller::PlaybackRuntimeState;
use super::playback_controller::PlaybackTrack;
use crate::render::wake::WakeSignal;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SendError, Sender};
use std::time::Duration;

#[derive(Debug)]
pub(super) enum MetadataUpdate {
    Unchanged,
    Set(PlaybackTrack),
    Clear,
}

#[derive(Debug)]
pub(super) struct MprisSyncPayload {
    // Every latest-value snapshot retains Identity, even when updates coalesce.
    // Windows 的 SMTC 与 macOS 的「正在播放」显示名都由系统按进程决定，读不到这个字段。
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    pub(super) identity: Arc<String>,
    pub(super) playback: PlaybackRuntimeState,
    pub(super) position: Duration,
    pub(super) metadata: MetadataUpdate,
}

/// 只保留最新的状态、位置和 Identity；元数据则保留最后一次尚未消费的显式变更。
/// 从空槽变为非空时才通知消费者。取走后即释放槽位，不在系统 API 调用期间持锁。
#[derive(Clone, Default)]
struct PendingSnapshot(Arc<Mutex<Option<MprisSyncPayload>>>);

impl PendingSnapshot {
    fn push(&self, mut next: MprisSyncPayload) -> bool {
        let mut slot = self.0.lock();
        let notify = slot.is_none();
        if matches!(next.metadata, MetadataUpdate::Unchanged)
            && let Some(previous) = slot.take()
        {
            next.metadata = previous.metadata;
        }
        *slot = Some(next);
        notify
    }

    fn take(&self) -> Option<MprisSyncPayload> {
        self.0.lock().take()
    }
}

#[derive(Clone)]
struct ControlSender {
    tx: Sender<MprisControlEvent>,
    wake: WakeSignal,
}

impl ControlSender {
    fn channel(wake: WakeSignal) -> (Self, Receiver<MprisControlEvent>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx, wake }, rx)
    }

    fn send(&self, event: MprisControlEvent) -> Result<(), SendError<MprisControlEvent>> {
        self.tx.send(event)?;
        self.wake.notify();
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum MprisControlEvent {
    Play,
    Pause,
    // SMTC 把物理播放/暂停键折算成 Play 或 Pause，也只有绝对定位，不产生下面两种事件。
    #[cfg_attr(windows, allow(dead_code))]
    PlayPause,
    Stop,
    Next,
    Previous,
    // macOS 的「正在播放」同样只有绝对定位。
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    SeekRelativeMicros(i64),
    SeekAbsoluteMicros(i64),
}

#[cfg(target_os = "linux")]
mod imp {
    use super::super::cache_maintenance::cleanup_cache_dir;
    use super::{
        ControlSender, MetadataUpdate, MprisControlEvent, MprisSyncPayload, PendingSnapshot,
    };
    use crate::data::config::CacheConfig;
    use crate::launch;
    use crate::render::wake::WakeSignal;

    use mpris_server::Metadata;
    use mpris_server::PlaybackStatus;
    use mpris_server::Player;
    use mpris_server::Time;
    use mpris_server::zbus;
    use parking_lot::Mutex;
    use std::collections::hash_map::DefaultHasher;
    use std::fmt::Write;
    use std::fs;
    use std::hash::Hash;
    use std::hash::Hasher;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;
    use std::time::Instant;

    pub struct MprisBridge {
        tx: see::unsync::Sender<()>,
        pending: PendingSnapshot,
        event_rx: Receiver<MprisControlEvent>,
    }

    impl MprisBridge {
        pub fn new(
            cache_root: &Path,
            cache_policy: &CacheConfig,
            identity: std::sync::Arc<String>,
            wake: WakeSignal,
        ) -> Self {
            let art_dir = cache_root.join("mpris_art");

            let (tx, mut rx) = see::unsync::channel(());
            let pending = PendingSnapshot::default();
            let inbox = pending.clone();
            let (event_tx, event_rx) = ControlSender::channel(wake);
            let cache_policy = cache_policy.clone();

            let task = async move {
                let startup_dir = art_dir.clone();
                let startup_policy = cache_policy.clone();
                if compio::runtime::spawn_blocking(move || {
                    let _ = fs::create_dir_all(&startup_dir);
                    let _ = cleanup_cache_dir(&startup_dir, &startup_policy);
                })
                .await
                .is_err()
                {
                    log::warn!("mpris cache initialization task panicked");
                }
                let player = match Player::builder("cnmplayer")
                    .identity(identity.as_str())
                    .can_play(true)
                    .can_pause(true)
                    .can_seek(true)
                    .can_go_next(true)
                    .can_go_previous(true)
                    .build()
                    .await
                {
                    Ok(player) => player,
                    Err(err) => {
                        log::warn!("mpris player init failed: {err}");
                        return;
                    }
                };

                bind_control_callbacks(&player, &event_tx);

                launch(player.run());

                while rx.changed().await.is_ok() {
                    rx.mark_unchanged();
                    let Some(payload) = inbox.take() else {
                        continue;
                    };

                    if let Err(err) =
                        apply_snapshot(&player, &art_dir, &cache_policy, payload).await
                    {
                        log::debug!("mpris sync failed: {err}");
                    }
                }
            };
            launch(task);

            Self {
                tx,
                pending,
                event_rx,
            }
        }

        pub fn update(&self, payload: MprisSyncPayload) {
            if self.pending.push(payload) {
                let _ = self.tx.send(());
            }
        }

        pub fn drain_control_events(&self) -> Vec<MprisControlEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.event_rx.try_recv() {
                out.push(ev);
            }
            out
        }
    }

    fn bind_control_callbacks(player: &Player, event_tx: &ControlSender) {
        let tx = event_tx.clone();
        player.connect_play(move |_| {
            let _ = tx.send(MprisControlEvent::Play);
        });

        let tx = event_tx.clone();
        player.connect_pause(move |_| {
            let _ = tx.send(MprisControlEvent::Pause);
        });

        let tx = event_tx.clone();
        player.connect_play_pause(move |_| {
            let _ = tx.send(MprisControlEvent::PlayPause);
        });

        let tx = event_tx.clone();
        player.connect_stop(move |_| {
            let _ = tx.send(MprisControlEvent::Stop);
        });

        let tx = event_tx.clone();
        player.connect_next(move |_| {
            let _ = tx.send(MprisControlEvent::Next);
        });

        let tx = event_tx.clone();
        player.connect_previous(move |_| {
            let _ = tx.send(MprisControlEvent::Previous);
        });

        let tx = event_tx.clone();
        player.connect_seek(move |_, offset| {
            let _ = tx.send(MprisControlEvent::SeekRelativeMicros(offset.as_micros()));
        });

        let tx = event_tx.clone();
        player.connect_set_position(move |_, _, position| {
            let _ = tx.send(MprisControlEvent::SeekAbsoluteMicros(position.as_micros()));
        });
    }

    async fn apply_snapshot(
        player: &Player,
        art_dir: &Path,
        cache_policy: &CacheConfig,
        payload: MprisSyncPayload,
    ) -> zbus::Result<()> {
        if player.identity().as_str() != payload.identity.as_str() {
            player.set_identity(payload.identity.as_str()).await?;
        }

        player
            .set_playback_status(match payload.playback {
                super::PlaybackRuntimeState::Playing => PlaybackStatus::Playing,
                super::PlaybackRuntimeState::Paused => PlaybackStatus::Paused,
                super::PlaybackRuntimeState::Stopped => PlaybackStatus::Stopped,
            })
            .await?;

        player.set_position(time_from_duration(payload.position));

        match payload.metadata {
            MetadataUpdate::Unchanged => {}
            MetadataUpdate::Clear => player.set_metadata(Metadata::new()).await?,
            MetadataUpdate::Set(track) => {
                let art_dir = art_dir.to_path_buf();
                let cache_policy = cache_policy.clone();
                match compio::runtime::spawn_blocking(move || {
                    build_metadata(&art_dir, &cache_policy, &track)
                })
                .await
                {
                    Ok(metadata) => player.set_metadata(metadata).await?,
                    Err(_) => log::warn!("mpris metadata export task panicked"),
                }
            }
        }

        Ok(())
    }

    fn build_metadata(
        art_dir: &Path,
        cache_policy: &CacheConfig,
        track: &super::PlaybackTrack,
    ) -> Metadata {
        let mut metadata = Metadata::new();

        if !track.title.trim().is_empty() {
            metadata.set_title(Some(track.title.clone()));
        }
        if !track.artist.trim().is_empty() {
            metadata.set_artist(Some([track.artist.clone()]));
            metadata.set_album_artist(Some([track.artist.clone()]));
        }
        if !track.album.trim().is_empty() {
            metadata.set_album(Some(track.album.clone()));
        }
        if track.duration_ms > 0 {
            metadata.set_length(Some(Time::from_micros(
                track
                    .duration_ms
                    .saturating_mul(1000)
                    .clamp(i64::MIN / 2, i64::MAX / 2),
            )));
        }

        if !track.song_id.trim().is_empty() {
            metadata.set_url(Some(format!(
                "https://music.163.com/#/song?id={}",
                track.song_id
            )));
            metadata.set_comment(Some([format!("song_id={}", track.song_id)]));
        }

        if let Some(lyrics) = &track.lyrics
            && !lyrics.is_empty()
        {
            let text = lyrics
                .iter()
                .map(|line| line.text.trim())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                metadata.set_lyrics(Some(text));
            }
        }

        if let Some(bytes) = track.cover.as_deref()
            && !bytes.is_empty()
            && let Some(art_url) =
                persist_cover_as_file_url(art_dir, cache_policy, &track.song_id, bytes)
        {
            metadata.set_art_url(Some(art_url));
        }

        metadata
    }

    fn persist_cover_as_file_url(
        art_dir: &Path,
        cache_policy: &CacheConfig,
        song_id: &str,
        bytes: &[u8],
    ) -> Option<String> {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let hash = hasher.finish();

        let safe_id = sanitize_for_filename(song_id);
        let filename = format!("{}_{}.img", safe_id, hash);
        let path = art_dir.join(filename);

        if !path.is_file() {
            fs::write(&path, bytes).ok()?;
            cleanup_art_dir_throttled(art_dir, cache_policy);
            // 清理可能按容量把刚写的文件也删了，补写一次。
            if !path.is_file() {
                fs::write(&path, bytes).ok()?;
            }
        }

        file_url(&path)
    }

    fn file_url(path: &Path) -> Option<String> {
        let path = std::path::absolute(path).ok()?;
        let bytes = path.as_os_str().as_bytes();
        let mut url = String::with_capacity("file://".len() + bytes.len());
        url.push_str("file://");
        for &byte in bytes {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
                url.push(char::from(byte));
            } else {
                write!(url, "%{byte:02X}").ok()?;
            }
        }
        Some(url)
    }

    /// `cleanup_cache_dir` 会 `read_dir` 整个目录并对每个文件取 metadata，
    /// 开销随封面数量线性增长。原先每写一张封面就调一次，等于每次切歌
    /// 全目录扫描。这里限制最短间隔，把它摊薄成周期性维护。
    fn cleanup_art_dir_throttled(art_dir: &Path, cache_policy: &CacheConfig) {
        const MIN_INTERVAL: Duration = Duration::from_secs(300);
        static LAST_RUN: Mutex<Option<Instant>> = Mutex::new(None);

        let mut last = LAST_RUN.lock();
        if let Some(at) = *last
            && at.elapsed() < MIN_INTERVAL
        {
            return;
        }
        *last = Some(Instant::now());
        drop(last);

        let _ = cleanup_cache_dir(art_dir, cache_policy);
    }

    fn sanitize_for_filename(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for ch in input.chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                out.push(ch);
            }
        }
        if out.is_empty() {
            "track".to_string()
        } else {
            out
        }
    }

    fn time_from_duration(dur: std::time::Duration) -> Time {
        let micros_u128 = dur.as_micros();
        let micros = if micros_u128 > i64::MAX as u128 {
            i64::MAX
        } else {
            micros_u128 as i64
        };
        Time::from_micros(micros)
    }

    #[cfg(test)]
    mod tests;
}

/// Windows 系统媒体控件（SMTC），实现放在仓库的 windows/ 补丁目录。
#[cfg(windows)]
#[path = "../../windows/smtc.rs"]
mod imp;

/// macOS「正在播放」（MPNowPlayingInfoCenter / MPRemoteCommandCenter），实现放在仓库的 macos/ 补丁目录。
#[cfg(target_os = "macos")]
#[path = "../../macos/now_playing.rs"]
mod imp;

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod imp {
    use super::MprisControlEvent;
    use super::MprisSyncPayload;
    use crate::data::config::CacheConfig;
    use std::path::Path;

    pub struct MprisBridge;

    impl MprisBridge {
        pub fn new(
            _cache_root: &Path,
            _cache_policy: &CacheConfig,
            _identity: std::sync::Arc<String>,
            _wake: crate::render::wake::WakeSignal,
        ) -> Self {
            Self
        }

        pub fn update(&self, _payload: MprisSyncPayload) {}

        pub fn drain_control_events(&self) -> Vec<MprisControlEvent> {
            Vec::new()
        }
    }
}

pub(super) use imp::MprisBridge;

#[cfg(test)]
mod tests;
