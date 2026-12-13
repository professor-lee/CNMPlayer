mod app;
mod data;
mod lyrics;
#[cfg(target_os = "macos")]
#[path = "../macos/mod.rs"]
mod mac;
mod render;
mod status;
mod terminal;
mod tmplayer;
mod ui;
#[cfg(windows)]
#[path = "../windows/mod.rs"]
mod win;

use crate::render::frame_clock::FrameClock;
use crate::render::mark_animation_end_frame;
use anyhow::Result;
use app::App;
use app::playback_controller::PlaybackRepeatMode;
use app::playback_controller::PlaybackRuntimeState;
use compio::fs::{create_dir_all, remove_file};
use compio::runtime::spawn;
use compio::time::sleep;
use crossterm::event::{Event, EventStream, MouseEventKind};
use data::config::Config;
use data::theme_loader::ThemeLoader;
use directories::BaseDirs;
use ftail::Ftail;
use futures::{FutureExt, Stream, StreamExt, select_biased};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use see::unsync::Receiver;
#[cfg(unix)]
use std::io;
use std::io::Stdout;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::LazyLock;
use std::time::Instant;

impl From<PlaybackRuntimeState> for tmplayer::HostPlaybackState {
    fn from(state: PlaybackRuntimeState) -> Self {
        match state {
            PlaybackRuntimeState::Playing => Self::Playing,
            PlaybackRuntimeState::Paused => Self::Paused,
            PlaybackRuntimeState::Stopped => Self::Stopped,
        }
    }
}

impl From<PlaybackRepeatMode> for tmplayer::HostRepeatMode {
    fn from(mode: PlaybackRepeatMode) -> Self {
        match mode {
            PlaybackRepeatMode::Sequence => Self::Sequence,
            PlaybackRepeatMode::Shuffle => Self::Shuffle,
            PlaybackRepeatMode::LoopAll => Self::LoopAll,
            PlaybackRepeatMode::LoopOne => Self::LoopOne,
        }
    }
}

struct AppFullscreenBridge<'a> {
    app: &'a mut App,
}

impl tmplayer::HostPlaybackBridge for AppFullscreenBridge<'_> {
    async fn tick(&mut self) {
        self.app.fullscreen_tick_playback().await;
    }

    fn host_snapshot<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> std::result::Result<Buffer, B::Error> {
        capture_host_snapshot(terminal, self.app)
    }

    fn image_layer(&self) -> crate::render::native::Layer {
        self.app.covers.pipeline.layer.clone()
    }

    fn wake_signal(&self) -> crate::render::wake::WakeSignal {
        self.app.wake.clone()
    }

    fn metadata_signature(&self) -> u64 {
        self.app.fullscreen_metadata_signature()
    }

    fn runtime_snapshot(&self) -> tmplayer::HostPlaybackRuntimeSnapshot {
        let runtime = self.app.fullscreen_runtime_snapshot();
        tmplayer::HostPlaybackRuntimeSnapshot {
            current_index: runtime.current_index,
            current_liked: runtime.now_playing_liked,
            state: runtime.state.into(),
            repeat_mode: runtime.repeat_mode.into(),
            position: runtime.position,
            volume: runtime.volume,
            seeking: runtime.seeking,
            retrying: runtime.retrying,
            buffered: runtime.buffered,
            download: match runtime.download {
                None => tmplayer::DownloadIconState::Hidden,
                Some(app::download::DownloadState::NotDownloaded) => {
                    tmplayer::DownloadIconState::NotDownloaded
                }
                Some(app::download::DownloadState::Downloading) => {
                    tmplayer::DownloadIconState::Downloading
                }
                Some(app::download::DownloadState::Done) => tmplayer::DownloadIconState::Done,
            },
        }
    }

    fn pcm_ring(&self) -> std::sync::Arc<tmplayer::audio::pcm_tap::PcmRing> {
        self.app.pcm_ring()
    }

    fn snapshot(&mut self) -> tmplayer::HostPlaybackSnapshot {
        let snapshot = self.app.fullscreen_playback_snapshot();
        let Some(now) = snapshot.now_playing else {
            return tmplayer::HostPlaybackSnapshot {
                playlist_cover: snapshot.playlist_cover,
                current_liked: snapshot.now_playing_liked,
                repeat_mode: snapshot.repeat_mode.into(),
                ..Default::default()
            };
        };
        tmplayer::HostPlaybackSnapshot {
            playlist: snapshot
                .queue
                .iter()
                .map(tmplayer::FullscreenPlaylistItemSeed::from)
                .collect(),
            current_index: snapshot.current_index,
            playlist_cover: snapshot.playlist_cover,
            current_track: Some(
                now.fullscreen_track_seed(snapshot.current_index, snapshot.now_playing_liked),
            ),
            current_liked: snapshot.now_playing_liked,
            state: snapshot.state.into(),
            repeat_mode: snapshot.repeat_mode.into(),
            position: snapshot.position,
        }
    }

    fn config_signature(&self) -> u64 {
        self.app.fullscreen_config_signature()
    }

    fn vip_audio_unlocked(&self) -> bool {
        self.app.vip_audio_unlocked
    }

    fn config_snapshot(&self) -> Config {
        self.app.fullscreen_config_snapshot()
    }

    async fn apply_config_sync(&mut self, config: Config) {
        self.app.fullscreen_apply_config_sync(config).await;
    }

    async fn toggle_play_pause(&mut self) {
        self.app.fullscreen_toggle_play_pause().await;
    }

    async fn play_previous(&mut self) {
        self.app.fullscreen_play_previous().await;
    }

    async fn play_next(&mut self) {
        self.app.fullscreen_play_next().await;
    }

    async fn play_queue_index(&mut self, index: usize) {
        self.app.fullscreen_play_queue_index(index).await;
    }

    fn request_queue_page(&mut self) {
        self.app.fullscreen_request_queue_page();
    }

    fn seek_to_ratio(&mut self, ratio: f32) {
        self.app.fullscreen_seek_to_ratio(ratio);
    }

    fn set_volume(&mut self, volume: f32) {
        self.app.fullscreen_set_volume(volume);
    }

    fn toggle_repeat_mode(&mut self) {
        self.app.fullscreen_toggle_repeat_mode();
    }

    async fn toggle_like_current(&mut self) {
        self.app.fullscreen_toggle_like().await;
    }

    fn download_current(&mut self) {
        self.app.download_current_song();
    }
}

pub struct Storage {
    cache: PathBuf,
    config: PathBuf,
}

fn try_get_storage() -> Option<Storage> {
    let app = "cnmplayer";
    let base = BaseDirs::new()?;
    let cache = base.cache_dir().join(app);
    let config = base.config_dir().join(app);
    let storage = Storage { cache, config };
    Some(storage)
}

fn stroage_or_abort() -> Storage {
    let msg = "Failed to initialize workdir, abort!";
    try_get_storage().expect(msg)
}

pub static STORAGE: LazyLock<Storage> = LazyLock::new(stroage_or_abort);

/// 原生音频库（ALSA/PipeWire 等）绕过 log crate 直接写 stderr，而 TUI 画面走 stdout，
/// 两者指向同一个 tty 时告警就会糊在画面上。这里把 fd 2 整体引向文件。
///
/// 单独用一个文件：ftail 以 `append(false)` 持有 `Player.log` 的写偏移，
/// 若共用同一文件，它与原生库会互相覆盖。
#[cfg(unix)]
fn redirect_stderr_to_file(path: &std::path::Path) -> Result<()> {
    use std::os::fd::AsRawFd;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // 复制成功后原 fd 关闭也不影响 fd 2。
    if unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) } == -1 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
use crate::win::stderr::redirect_stderr_to_file;

/// 单个日志文件的体积上限（MB）。超出后 ftail 轮转为 `.old`，
/// 而 stderr 文件由 `trim_stderr_log_if_needed` 就地截断。
const LOG_MAX_FILE_SIZE_MB: u64 = 4;

/// 程序日志；状态与报错都写到这里（见 `status`）。
static LOG_PATH: LazyLock<PathBuf> = LazyLock::new(|| STORAGE.cache.join("Player.log"));

#[cfg(any(unix, windows))]
pub static STDERR_LOG_PATH: LazyLock<PathBuf> =
    LazyLock::new(|| STORAGE.cache.join("Player.stderr.log"));

/// stderr 文件超限就截断。fd 2 以 `O_APPEND` 打开（Windows 句柄为 `FILE_APPEND_DATA`），
/// 截断只是把长度归零，写偏移由内核在每次写入时重算，不会产生空洞。
#[cfg(any(unix, windows))]
pub fn trim_stderr_log_if_needed() {
    let path = &*STDERR_LOG_PATH;
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= LOG_MAX_FILE_SIZE_MB * 1024 * 1024 {
        return;
    }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_len(0);
    }
}

#[cfg(not(any(unix, windows)))]
pub fn trim_stderr_log_if_needed() {}

async fn init_logger() -> Result<()> {
    create_dir_all(&STORAGE.cache).await?;
    let log_file = &*LOG_PATH;
    let _ = remove_file(&log_file).await;
    // ftail 轮转产生的历史文件不会自己消失，启动时一并清掉。
    for suffix in ["old", "old1", "old2", "old3"] {
        let _ = remove_file(log_file.with_extension(format!("log.{suffix}"))).await;
    }

    #[cfg(any(unix, windows))]
    {
        let stderr_file = STDERR_LOG_PATH.clone();
        let _ = remove_file(&stderr_file).await;
        redirect_stderr_to_file(&stderr_file)?;
    }

    let ftail = Ftail::new()
        .max_file_size(LOG_MAX_FILE_SIZE_MB)
        .single_file_env_level(log_file, false);
    Ok(ftail.init()?)
}

#[cfg(not(target_os = "macos"))]
#[compio::main]
async fn main() -> Result<()> {
    app_main().await
}

/// macOS：主线程要跑 Cocoa 事件循环（「正在播放」依赖它），程序主体与 compio 运行时改到子线程，
/// 见 `macos/main_thread.rs`。
#[cfg(target_os = "macos")]
fn main() -> Result<()> {
    mac::main_thread::run(|| {
        compio::runtime::RuntimeBuilder::new()
            .build()?
            .block_on(app_main())
    })
}

async fn app_main() -> Result<()> {
    init_logger().await?;
    install_panic_hook();
    let result = run().await;
    // fd 2 已重定向到日志文件，致命错误也要进退出报告才能出现在主终端上。
    if let Err(err) = &result {
        status::error(format!("{err:#}"));
    }
    status::print_error_report(&LOG_PATH);
    result
}

/// `panic = "abort"`：钩子返回后进程直接终止，不会再走 `run` 里的终端恢复与退出报告，
/// 所以在这里先恢复终端、记下 panic，再把本次运行的报错输出到主终端。
/// 原钩子随后照常运行，其输出（含 backtrace）写入已重定向的 stderr 日志。
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        terminal::restore_after_panic();
        status::error(format!("panic: {info}"));
        status::print_error_report(&LOG_PATH);
        default_hook(info);
    }));
}

async fn run() -> Result<()> {
    let config = compio::runtime::spawn_blocking(Config::load_or_default)
        .await
        .map_err(|_| anyhow::anyhow!("configuration load task panicked"))??;
    status::set_language(config.language);
    let theme = ThemeLoader::load_async(&config.theme)
        .await
        .unwrap_or_default();
    let mut app = App::new(config, theme).await?;

    let guard = terminal::TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    let run_result = run_app(&mut terminal, &mut app).await;
    let release = app.covers.pipeline.layer.release(terminal.backend_mut());
    let run_result = run_result.and(release.map_err(Into::into));
    drop(terminal);
    let restore_result = guard.restore();
    if run_result.is_err() {
        app.shutdown_downloads().await;
    }
    let persistence_result = app.flush_persistence();
    // app_main 只报告返回的首个错误；不能因此漏掉退出时最后一条写盘失败。
    if (run_result.is_err() || restore_result.is_err())
        && let Err(error) = &persistence_result
    {
        status::error(format!("{error:#}"));
    }
    run_result?;
    restore_result?;
    persistence_result
}

pub fn launch<F: Future + 'static>(future: F) {
    spawn(future).detach();
}

pub fn state<T, S>(source: S) -> Receiver<T>
where
    T: Default + 'static,
    S: Stream<Item = T> + 'static,
{
    let (tx, rx) = see::unsync::channel(T::default());
    launch(async move {
        let mut source = pin!(source);
        while let Some(item) = source.next().await {
            if tx.send(item).is_err() {
                break;
            }
        }
    });

    rx
}

fn input_event(early: Vec<Event>) -> impl Stream<Item = impl AsyncFn(&mut App)> {
    futures::stream::iter(early.into_iter().map(Ok))
        .chain(EventStream::new())
        .filter_map(async |x| {
            let x = x.ok()?;
            match x {
                Event::Key(_) | Event::Resize(_, _) => (),
                Event::Mouse(e)
                    if matches!(
                        e.kind,
                        MouseEventKind::Down(_)
                            | MouseEventKind::Up(_)
                            | MouseEventKind::Drag(_)
                            | MouseEventKind::ScrollUp
                            | MouseEventKind::ScrollDown
                    ) => {}
                _ => return None,
            }
            let d = async move |app: &mut App| {
                match x {
                    Event::Key(key) => app.handle_key(key).await,
                    Event::Mouse(mouse) => app.handle_mouse(mouse).await,
                    Event::Resize(..) => app.config.terminal.refresh_size(),
                    _ => {}
                };
                app.sync_on_change();
            };
            Some(d)
        })
}

async fn run_app(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut App) -> Result<()> {
    // The probe owns input only between the first loading frame and EventStream.
    terminal.draw(|frame| ui::draw(frame, app))?;
    let (capabilities, early) = compio::runtime::spawn_blocking(terminal::graphics::detect)
        .await
        .map_err(|_| anyhow::anyhow!("terminal detection task panicked"))?;
    app.config.terminal = capabilities;
    let mut input = pin!(input_event(early));
    let mut clock = FrameClock::new(app.config.ui_fps, Instant::now());
    let mut was_continuous = false;

    loop {
        let now = Instant::now();
        clock.set_fps(app.config.ui_fps, now);
        app.tick().await;
        app.prepare_page_transition(terminal)?;
        let continuous = app.should_continuous_redraw();
        mark_animation_end_frame(&mut clock, was_continuous, continuous);
        if app.covers.poll() {
            clock.mark_dirty();
        }
        clock.set_continuous(continuous);
        was_continuous = continuous;

        if app.consume_fullscreen_launch_request() {
            let bootstrap = app.build_fullscreen_bootstrap();
            launch_tmplayer_fullscreen(terminal, app, bootstrap).await?;
            clock.mark_dirty();
            continue;
        }
        if app.should_quit {
            app.persist_playback_memory_on_exit();
            app.persist_session_cookie();
            app.shutdown_downloads().await;
            app.flush_listen_session_on_exit().await;
            break Ok(());
        }

        if clock.due(Instant::now()) {
            app.update_main_spectrum(Instant::now())?;
            let mut cursor = None;
            terminal.draw(|frame| {
                ui::draw(frame, app);
                cursor = ui::draw_settings(frame, app);
                app.covers.pipeline.compose(frame.buffer_mut());
            })?;
            app.covers
                .pipeline
                .layer
                .flush(terminal.backend_mut(), cursor)?;
            app.covers.prepare();
            app.page_transition_presented(Instant::now());
            clock.presented(Instant::now());
        }

        let wait = clock.next_deadline();

        select_biased! {
            f = input.next().fuse() => if let Some(f) = f {
                f(app).await;
                clock.mark_dirty();
            },
            _ = app.wake.wait().fuse() => clock.mark_dirty(),
            _ = sleep(wait).fuse() => clock.mark_dirty(),
        }
    }
}

async fn launch_tmplayer_fullscreen(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    bootstrap: tmplayer::FullscreenBootstrap,
) -> Result<()> {
    app.cancel_page_transition();
    let host_snapshot = capture_host_snapshot(terminal, app)?;
    app.reset_main_spectrum();

    let config = app.config.clone();
    app.set_fullscreen_context(true);
    let mut bridge = AppFullscreenBridge { app };
    let exit =
        match tmplayer::run_fullscreen(terminal, &config, bootstrap, host_snapshot, &mut bridge)
            .await
        {
            Ok(exit) => Some(exit),
            Err(err) => {
                status::error(format!(
                    "{}: {err}",
                    status::localized("全屏页运行失败", "Fullscreen page failed")
                ));
                None
            }
        };
    app.set_fullscreen_context(false);
    app.config.terminal.refresh_size();
    app.reset_main_spectrum();
    match exit {
        Some(tmplayer::FullscreenExit::QuitApplication) => app.should_quit = true,
        Some(tmplayer::FullscreenExit::BackToHostOpenSettings) => {
            app.open_settings_from_fullscreen()
        }
        Some(tmplayer::FullscreenExit::BackToHostOpenAuthor(index)) => {
            app.open_author_page_from_fullscreen(index)
        }
        Some(tmplayer::FullscreenExit::BackToHostOpenAlbum) => {
            app.open_album_page_from_fullscreen()
        }
        Some(tmplayer::FullscreenExit::BackToHost) | None => {}
    }
    Ok(())
}

fn capture_host_snapshot<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
) -> std::result::Result<Buffer, B::Error> {
    app.covers.poll();
    let snapshot = render::snapshot::capture(terminal, |frame| {
        ui::draw(frame, app);
        let _ = ui::draw_settings(frame, app);
    })?;
    app.covers.prepare();
    Ok(snapshot)
}
