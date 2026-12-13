//! 启动初始化：加载页先出，网络初始化在后台任务里按步骤推进。
//!
//! 终端接管屏幕（`main` 里 `TerminalGuard::enter`）发生在 `App::new` 之后，所以只有把
//! 登录恢复、推荐加载这些网络步骤搬进后台任务，加载页才可能显示真实进度，
//! 而不是一段屏幕上毫无反馈的等待。
//!
//! 后台任务与主循环之间只传数据（`StartupEvent`），所有状态改写都在主循环
//! 的 `apply_startup_event` 里发生——与封面/歌词 worker 同一套模式。

use super::App;
use super::Page;
use super::api::ApiState;
use super::auth::AccountProfile;
use super::auth::QrLoginCode;
use super::auth::fetch_account_profile;
use super::auth::fetch_qr_login_code;
use super::auth::fetch_vip_unlocked;
use super::home::HomeTile;
use super::home::fetch_home_tiles;
use super::likes::fetch_liked_song_ids;
use super::roam::fetch_private_roam_songs;
use super::text::lang_text;
use super::tracks::PlaylistTrack;
use crate::data::config::Config;
use crate::data::config::Language;
use crate::data::playback_session;
use crate::data::playback_session::PlaybackSessionRecord;
use crate::data::private_roam::PrivateRoamMode;
use crate::status;
use crate::tmplayer::data::about::record_release_check;
use compio::runtime::JoinHandle;
use semver::Version;
use std::collections::HashSet;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;
use std::time::Instant;

/// 启动初始化的总预算：超出后放弃剩余步骤，用已到手的数据进主界面。
///
/// cyper 客户端没有内置请求超时，只靠网络自身可能长时间挂住；这里给整条
/// 链路一个上限，保证加载页一定会结束。
const STARTUP_INIT_BUDGET: Duration = Duration::from_secs(12);
/// 单步超时上限：一次挂死不许吃光整条预算。
const STARTUP_INIT_STEP_TIMEOUT: Duration = Duration::from_secs(6);
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/professor-lee/CNMPlayer/releases/latest";
const RELEASE_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

fn newer_release(current: &str, body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Release<'a> {
        tag_name: &'a str,
        draft: bool,
        prerelease: bool,
    }

    // serde 也允许用位置数组反序列化结构体；该端点只接受具名字段的对象。
    if !body.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    let release: Release<'_> = serde_json::from_slice(body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }
    let tag = release.tag_name;
    let latest = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    let current = Version::parse(current).ok()?;
    // 构建元数据不参与版本优先级比较，也不显示在更新提示里。
    if !latest.pre.is_empty() || !latest.cmp_precedence(&current).is_gt() {
        return None;
    }
    Some(format!(
        "{}.{}.{}",
        latest.major, latest.minor, latest.patch
    ))
}

async fn check_latest_release(
    builder: cyper::ClientBuilder,
    url: &str,
    current: &str,
    timeout: Duration,
) -> Option<String> {
    // 不复用音乐请求的默认头或会话；只请求一次，响应头和正文共用一个截止时间。
    compio::time::timeout(timeout, async {
        let client = builder
            .redirect(cyper::redirect::Policy::none())
            .build()
            .ok()?;
        let response = client
            .get(url)
            .ok()?
            .header(
                http::header::USER_AGENT,
                concat!("CNMPlayer/", env!("CARGO_PKG_VERSION")),
            )
            .ok()?
            .send()
            .await
            .ok()?;
        if response.status() != http::StatusCode::OK {
            return None;
        }
        newer_release(current, &response.bytes().await.ok()?)
    })
    .await
    .ok()
    .flatten()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionSource {
    Missing,
    Saved,
    JustLoggedIn,
}

/// 后台初始化任务上报的进度与结果。
enum StartupEvent {
    /// 又有一步完成（累计已完成步数）。
    Step {
        done: usize,
    },
    /// 存档 cookie 校验通过。
    SessionRestored {
        cookie: Option<String>,
    },
    /// 存档 cookie 已失效（存档已清除）。
    SessionRejected,
    /// 登录态没校验成（网络等原因），存档保持不动。
    SessionUnavailable,
    /// 会员音质权限。
    Vip {
        unlocked: bool,
    },
    /// 账号档案。
    Account(AccountProfile),
    ///「我喜欢的音乐」id 集合；失败时为 `None`，沿用旧缓存。
    Liked {
        ids: Option<HashSet<String>>,
    },
    /// 私人漫游的新歌批次。
    Roam {
        tracks: Vec<PlaylistTrack>,
    },
    /// 首页推荐 tile。
    Home {
        tiles: Vec<HomeTile>,
    },
    /// 扫码登录二维码。
    QrCode(QrLoginCode),
    Release(Option<String>),
    Error(String),
    /// 只有完成读盘后才交给 UI 更新队列，超时不再需要回滚半个播放状态。
    Done {
        api: ApiState,
        playback: Result<Option<Box<PlaybackSessionRecord>>, String>,
    },
}

/// 启动初始化任务与加载页进度。
pub(super) struct StartupInit {
    rx: Option<Receiver<StartupEvent>>,
    _runner: Option<JoinHandle<()>>,
    step_done: usize,
    step_total: usize,
    step_started_at: Instant,
    finished: bool,
}

impl StartupInit {
    /// 没有后台任务时的占位状态。
    pub(super) fn detached() -> Self {
        Self {
            rx: None,
            _runner: None,
            step_done: 0,
            step_total: 1,
            step_started_at: Instant::now(),
            finished: true,
        }
    }

    /// 启动后台初始化任务；`steps` 是计划步数，决定进度条分母。
    /// `roam` 为 `None` 时跳过私人漫游刷新，否则按该模式拉取。
    pub(super) fn spawn(
        config: Config,
        api: ApiState,
        has_saved_session: bool,
        roam: Option<PrivateRoamMode>,
        steps: usize,
    ) -> Self {
        let source = if has_saved_session {
            SessionSource::Saved
        } else {
            SessionSource::Missing
        };
        Self::start(config, api, source, roam, steps)
    }

    pub(super) fn after_login(
        config: Config,
        api: ApiState,
        roam: Option<PrivateRoamMode>,
    ) -> Self {
        // 已经完成交互登录，不能再次校验存档或重复计算这一步。
        let (steps, _) = initial_plan(true, roam.is_none());
        Self::start(config, api, SessionSource::JustLoggedIn, roam, steps - 1)
    }

    fn start(
        config: Config,
        api: ApiState,
        source: SessionSource,
        roam: Option<PrivateRoamMode>,
        steps: usize,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake = api.wake_signal();
        let runner = compio::runtime::spawn(async move {
            let session = run_startup_init(api, config, source, roam, &tx);
            let done = if source == SessionSource::JustLoggedIn {
                session.await
            } else {
                // 仅冷启动时并行检查，不占登录链的步骤，进入主界面前两处 about 已共享结果。
                let check = check_latest_release(
                    cyper::Client::builder(),
                    LATEST_RELEASE_URL,
                    env!("CARGO_PKG_VERSION"),
                    RELEASE_CHECK_TIMEOUT,
                );
                let (done, version) = futures::join!(session, check);
                let _ = tx.send(StartupEvent::Release(version));
                done
            };
            let _ = tx.send(done);
            wake.notify();
        });
        Self {
            rx: Some(rx),
            _runner: Some(runner),
            step_total: steps.max(1),
            step_done: 0,
            step_started_at: Instant::now(),
            finished: false,
        }
    }

    /// 计划塌缩到当前进度（登录态不可用时只剩「准备扫码」一步）。
    fn collapse_to_done(&mut self) {
        self.step_total = self.step_done.max(1);
        self.step_started_at = Instant::now();
    }

    /// 推进到 `done` 步（只前进，不回退）。
    fn mark_done(&mut self, done: usize) {
        if done <= self.step_done {
            return;
        }
        self.step_done = done.min(self.step_total);
        self.step_started_at = Instant::now();
    }

    /// 主循环自己完成的一步（播放记忆恢复由主循环执行）。
    fn complete_step(&mut self) {
        self.mark_done(self.step_done.saturating_add(1));
    }

    pub(super) fn step_done(&self) -> usize {
        self.step_done
    }

    pub(super) fn step_total(&self) -> usize {
        self.step_total
    }

    /// 当前步已进行的时长，用于单步内的进度缓动。
    pub(super) fn step_elapsed(&self) -> f32 {
        self.step_started_at.elapsed().as_secs_f32()
    }

    /// 后台任务是否已经结束（没有任务时视为已结束）。
    pub(super) fn finished(&self) -> bool {
        self.finished
    }

    /// 排空后台事件（非阻塞）。
    fn drain(&mut self) -> Vec<StartupEvent> {
        if self.finished {
            return Vec::new();
        }
        let Some(rx) = self.rx.as_ref() else {
            return Vec::new();
        };

        let mut events = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                // 任务结束：`Done` 之后残留的事件已全部取出。
                Err(TryRecvError::Disconnected) => {
                    self.finished = true;
                    break;
                }
            }
        }
        events
    }
}

/// 启动计划：待执行步数与加载页结束后的落点。
///
/// 步数对应后台任务真会上报的次数：校验登录态 → 会员权限 → 账号与喜爱列表
/// →（私人漫游）→ 首页推荐，再加上由主循环收尾的播放记忆恢复。
pub(super) fn initial_plan(has_saved_cookie: bool, skip_roam: bool) -> (usize, Page) {
    if !has_saved_cookie {
        // 未登录：只把二维码准备好。
        return (1, Page::Login);
    }

    (5 + usize::from(!skip_roam), Page::Home)
}

/// 在剩余预算内执行一步；超时返回 `None`（该步会被跳过）。
async fn step<F: Future>(deadline: Instant, future: F) -> Option<F::Output> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .min(STARTUP_INIT_STEP_TIMEOUT);
    if remaining.is_zero() {
        return None;
    }

    compio::time::timeout(remaining, future).await.ok()
}

async fn load_playback_memory(
    deadline: Instant,
    lang: Language,
) -> Result<Option<Box<PlaybackSessionRecord>>, String> {
    let result = step(deadline, async {
        compio::runtime::spawn_blocking(playback_session::load).await
    })
    .await;
    let detail = match result {
        Some(Ok(Ok(record))) => return Ok(record.map(Box::new)),
        Some(Ok(Err(error))) => format!("{error:#}"),
        Some(Err(_)) => lang_text(lang, "读取任务异常退出", "the load task panicked").to_owned(),
        None => {
            return Err(lang_text(
                lang,
                "播放记忆恢复超时，跳过本次恢复",
                "Playback memory restore timed out; skipped this attempt",
            )
            .to_owned());
        }
    };
    Err(format!(
        "{}: {detail}",
        lang_text(
            lang,
            "播放记忆读取失败，保留原文件",
            "Playback memory could not be read; original preserved"
        )
    ))
}

/// 启动恢复与交互登录共用初始化链；只有存档需要校验。
async fn run_startup_init(
    mut api: ApiState,
    config: Config,
    source: SessionSource,
    roam: Option<PrivateRoamMode>,
    tx: &Sender<StartupEvent>,
) -> StartupEvent {
    let lang = config.language;
    let deadline = Instant::now() + STARTUP_INIT_BUDGET;
    let mut done = 0usize;

    let mut restored = source == SessionSource::JustLoggedIn;
    if source == SessionSource::Saved {
        match step(deadline, api.validate_session()).await {
            Some(Ok(true)) => {
                restored = true;
                let _ = tx.send(StartupEvent::SessionRestored {
                    cookie: api.session_cookie(),
                });
            }
            Some(Ok(false)) => {
                let _ = tx.send(StartupEvent::SessionRejected);
            }
            Some(Err(err)) => {
                log::debug!(
                    "{}: {err}",
                    lang_text(
                        lang,
                        "启动登录态校验失败",
                        "Startup session validation failed"
                    )
                );
                let _ = tx.send(StartupEvent::SessionUnavailable);
            }
            None => {
                log::warn!(
                    "{}",
                    lang_text(
                        lang,
                        "启动登录态校验超时",
                        "Startup session validation timed out"
                    )
                );
                let _ = tx.send(StartupEvent::SessionUnavailable);
            }
        }
        done += 1;
        let _ = tx.send(StartupEvent::Step { done });
    }

    if !restored {
        // 校验失败不能将旧 MUSIC_U 交给下一次登录尝试。网络原因导致的
        // SessionUnavailable 只清内存，不删除磁盘存档。
        if source == SessionSource::Saved {
            api.clear_cookie();
        }
        match step(deadline, fetch_qr_login_code(&mut api, lang)).await {
            Some(Ok(code)) => {
                let _ = tx.send(StartupEvent::QrCode(code));
            }
            Some(Err(err)) => {
                let _ = tx.send(StartupEvent::Error(format!("{err:#}")));
            }
            None => {
                let _ = tx.send(StartupEvent::Error(
                    lang_text(
                        lang,
                        "二维码获取超时，请按 Enter 重试",
                        "QR request timed out; press Enter to retry",
                    )
                    .to_owned(),
                ));
            }
        }
        let _ = tx.send(StartupEvent::Step { done: done.max(1) });
        return StartupEvent::Done {
            api,
            playback: Ok(None),
        };
    }

    let unlocked = step(deadline, fetch_vip_unlocked(&mut api)).await;
    if unlocked.is_none() {
        let _ = tx.send(StartupEvent::Error(
            lang_text(
                lang,
                "会员音质权限查询超时",
                "VIP audio access check timed out",
            )
            .to_owned(),
        ));
    }
    let _ = tx.send(StartupEvent::Vip {
        unlocked: unlocked.unwrap_or(false),
    });
    done += 1;
    let _ = tx.send(StartupEvent::Step { done });

    match step(deadline, fetch_account_profile(&mut api, lang)).await {
        Some(Ok(profile)) => {
            let uid = profile.uid.clone();
            let _ = tx.send(StartupEvent::Account(profile));
            match step(deadline, fetch_liked_song_ids(&mut api, &uid, lang)).await {
                Some(Ok(ids)) => {
                    let _ = tx.send(StartupEvent::Liked { ids: Some(ids) });
                }
                Some(Err(err)) => log::debug!(
                    "{}: {err}",
                    lang_text(lang, "喜爱列表刷新失败", "Liked songs refresh failed")
                ),
                None => log::warn!(
                    "{}",
                    lang_text(lang, "喜爱列表刷新超时", "Liked songs refresh timed out")
                ),
            }
            done += 1;
            let _ = tx.send(StartupEvent::Step { done });
        }
        Some(Err(err)) => log::debug!(
            "{}: {err}",
            lang_text(lang, "账号信息获取失败", "Account profile request failed")
        ),
        None => log::warn!(
            "{}",
            lang_text(
                lang,
                "账号信息获取超时",
                "Account profile request timed out"
            )
        ),
    }

    if let Some(mode) = roam {
        match step(deadline, fetch_private_roam_songs(&mut api, mode)).await {
            Some(tracks) => {
                if !tracks.is_empty() {
                    let _ = tx.send(StartupEvent::Roam { tracks });
                }
                done += 1;
                let _ = tx.send(StartupEvent::Step { done });
            }
            None => log::warn!(
                "{}",
                lang_text(lang, "私人漫游刷新超时", "Private roam refresh timed out")
            ),
        }
    }

    match step(
        deadline,
        fetch_home_tiles(&mut api, config.home_more_recommend),
    )
    .await
    {
        Some(tiles) => {
            let _ = tx.send(StartupEvent::Home { tiles });
            done += 1;
            let _ = tx.send(StartupEvent::Step { done });
        }
        None => {
            let _ = tx.send(StartupEvent::Error(
                lang_text(lang, "首页推荐加载超时", "Home recommendations timed out").to_owned(),
            ));
        }
    }

    let playback = if config.playback_memory && api.session_cookie().is_some() {
        load_playback_memory(deadline, lang).await
    } else {
        Ok(None)
    };
    StartupEvent::Done { api, playback }
}

impl App {
    /// 排空启动初始化事件并逐条应用。
    pub(super) async fn tick_startup_init(&mut self) {
        for event in self.startup.init.drain() {
            self.apply_startup_event(event).await;
        }

        // 兜底：任务若没落 `Done` 就结束（事件通道断开），加载页也必须能出去。
        if self.startup.init.finished()
            && self.page == Page::Loading
            && !self.startup.complete_requested
        {
            self.finish_startup_loading();
        }
    }

    async fn apply_startup_event(&mut self, event: StartupEvent) {
        match event {
            StartupEvent::Step { done } => self.startup.init.mark_done(done),
            StartupEvent::SessionRestored { cookie } => {
                self.session_cookie = cookie;
                // 校验时服务端刷新的 cookie 已合并进会话；有变化（含旧存档格式迁移）才写盘。
                self.persist_session_cookie();
                self.startup.target = Page::Home;
            }
            StartupEvent::SessionRejected => {
                self.clear_persisted_session();
                self.startup.target = Page::Login;
                self.startup.init.collapse_to_done();
            }
            StartupEvent::SessionUnavailable => {
                // 存档保持不动：下次启动还有机会直接恢复登录。
                self.startup.target = Page::Login;
                self.startup.init.collapse_to_done();
            }
            StartupEvent::Vip { unlocked } => self.vip_audio_unlocked = unlocked,
            StartupEvent::Account(profile) => self.apply_account_profile(profile),
            StartupEvent::Liked { ids } => {
                if let Some(ids) = ids {
                    self.apply_liked_song_ids(ids);
                }
            }
            StartupEvent::Roam { tracks } => self.apply_private_roam_refresh(tracks),
            StartupEvent::Home { tiles } => self.apply_home_tiles(tiles),
            StartupEvent::QrCode(code) => self.apply_qr_login_code(code),
            StartupEvent::Release(version) => record_release_check(version),
            StartupEvent::Error(message) => status::error(message),
            StartupEvent::Done { api, playback } => {
                self.api = api;
                if self.session_cookie.is_some() {
                    match playback {
                        Ok(Some(record)) if self.config.playback_memory => {
                            self.apply_playback_memory(*record).await;
                        }
                        Err(error) => status::error(error),
                        Ok(_) => {}
                    }
                    self.startup.init.complete_step();
                }
                self.finish_startup_loading();
            }
        }
    }
}

#[cfg(test)]
mod tests;
