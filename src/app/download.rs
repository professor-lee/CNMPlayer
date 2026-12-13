//! 下载：目标目录解析、任务管理（取流 → 落盘 → 写标签/封面/歌词）、取消与状态查询。
//!
//! 单线程 compio runtime：所有阻塞 IO 都经 `spawn_blocking`，网络与文件写全程 await。

use super::api::ApiState;
use crate::data::config::AudioQuality;
use crate::data::config::configured_download_directory;
use crate::data::icons::UiIcons;
use crate::launch;
use crate::status;
use anyhow::Context;
use anyhow::Result;
use compio::io::AsyncWrite;
use compio::io::AsyncWriteExt;
use directories::BaseDirs;
use directories::UserDirs;
use futures::Stream;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedSender;
use futures::channel::mpsc::unbounded;
use futures::channel::oneshot;
use futures::task::AtomicWaker;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::fmt::Display;
use std::future::poll_fn;
use std::io::Cursor;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;
use std::time::Instant;
use tempfile::TempPath;

/// 默认下载目录名：`{系统音乐目录}/cnmplayer/`。
const DOWNLOAD_DIR_NAME: &str = "cnmplayer";

/// 系统既没有音乐目录也没有家目录时的显示值（设置弹窗里照原样显示这个字面量）。
pub(crate) const DOWNLOAD_PATH_NULL: &str = "Null";

/// 认识这两种载荷（`type` 字段只会有这两个值；网易云的九个档位都落在这两容器里）。
const AUDIO_EXTENSIONS: [&str; 2] = ["mp3", "flac"];

/// 取链、等待响应头和获取元数据各自的上限，不是整首下载的上限。
const NET_PHASE_TIMEOUT: Duration = Duration::from_secs(30);
/// 只有收到非空正文才重置计时；慢速但持续有进展的下载不受总时长限制。
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_ATTEMPTS: usize = 3;
const DISK_BATCH_SIZE: usize = 256;
const DISK_CACHE_LIMIT: usize = 4096;

/// 下载按钮/图标三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DownloadState {
    NotDownloaded,
    Downloading,
    Done,
}

/// 三态对应的字形；`Downloading` 按相位取旋转帧（time-based，空闲节流下也自洽）。
pub(crate) fn state_glyph(state: DownloadState, phase: Duration, icons: UiIcons) -> char {
    match state {
        DownloadState::NotDownloaded => icons.download(),
        DownloadState::Done => icons.downloaded(),
        DownloadState::Downloading => icons.downloading(phase),
    }
}

/// 下载目录不可用的原因（文案由两端各自的 `lang_text` 生成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DownloadPathError {
    /// 不是绝对路径。
    NotAbsolute,
    /// 建不出来或不可写。
    NotWritable,
}

/// 用户在设置里填的下载目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DownloadPathChoice {
    /// 显式禁用下载（填的就是字面量 `Null`）。
    Disabled,
    /// 可写的绝对路径。
    Dir(PathBuf),
}

/// 解析实际使用的下载目录。
///
/// 优先级：用户自定义（`Null` = 显式禁用）→ 系统音乐目录下的 `cnmplayer/`
/// → `~/Music/cnmplayer/` → `None`（下载整体禁用，UI 不显示下载入口）。
pub(crate) fn resolve_download_root(custom: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = custom {
        return match parse_download_path(raw) {
            Ok(DownloadPathChoice::Dir(path)) => Some(path),
            Ok(DownloadPathChoice::Disabled) | Err(_) => None,
        };
    }

    if let Some(audio) = UserDirs::new().and_then(|dirs| dirs.audio_dir().map(Path::to_path_buf)) {
        return Some(audio.join(DOWNLOAD_DIR_NAME));
    }

    BaseDirs::new().map(|dirs| dirs.home_dir().join("Music").join(DOWNLOAD_DIR_NAME))
}

/// Pure syntax parsing for configuration/UI: never creates directories or probes disk.
/// Settings commits must additionally await [`validate_download_path`].
fn parse_download_path(raw: &str) -> Result<DownloadPathChoice, DownloadPathError> {
    let Some(path) = configured_download_directory(raw) else {
        return Ok(DownloadPathChoice::Disabled);
    };
    if !path.is_absolute() {
        return Err(DownloadPathError::NotAbsolute);
    }
    Ok(DownloadPathChoice::Dir(path.to_path_buf()))
}

/// Validate a settings edit without blocking the UI/reactor.
pub(crate) async fn validate_download_path(
    raw: &str,
) -> Result<DownloadPathChoice, DownloadPathError> {
    let choice = parse_download_path(raw)?;
    if let DownloadPathChoice::Dir(dir) = &choice {
        compio::fs::create_dir_all(dir)
            .await
            .map_err(|_| DownloadPathError::NotWritable)?;
        static PROBE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = PROBE_ID.fetch_add(1, Ordering::Relaxed);
        let probe = dir.join(format!(".cnmplayer-write-test-{}-{id}", std::process::id()));
        let file = compio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&probe)
            .await
            .map_err(|_| DownloadPathError::NotWritable)?;
        let close = file.close().await;
        let remove = compio::fs::remove_file(&probe).await;
        close
            .and(remove)
            .map_err(|_| DownloadPathError::NotWritable)?;
    }
    Ok(choice)
}

/// 文件名片段清理：路径分隔符换成 `-`（`AC/DC` → `AC-DC`）、其余非法字符丢掉、
/// 连续空白压成一个空格，空串回落 `fallback`。
fn sanitize_component(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        if matches!(ch, '/' | '\\' | ':') {
            out.push('-');
            continue;
        }
        if matches!(ch, '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        out.push(ch);
    }

    // 空白压缩：分隔符替换后容易留下连续空格（"A / B" → "A - B" 之外的情况）。
    let mut collapsed = String::with_capacity(out.len());
    let mut last_space = false;
    for ch in out.chars() {
        let is_space = ch.is_whitespace();
        if is_space && last_space {
            continue;
        }
        collapsed.push(if is_space { ' ' } else { ch });
        last_space = is_space;
    }

    let trimmed = collapsed.trim().trim_matches('.').trim();
    let mut text = if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    };

    // 单个组件的 sanity 上限（真正的字节预算在 download_file_stem 收口）。
    if text.chars().count() > 150 {
        text = text.chars().take(150).collect();
    }
    text
}

/// 文件名主干的字节预算：常见文件系统的 NAME_MAX 是 255 **字节**，
/// 为最长扩展名 `.flac` 留出余量；下载临时文件使用独立的短文件名。
/// CJK 每字 3 字节，按字符数截断挡不住这个上限（曾导致长标题必然
/// ENAMETOOLONG、整首下载固定失败）。
const STEM_BYTE_BUDGET: usize = 240;

/// 按字节预算在字符边界上截断。
fn truncate_bytes(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_string();
    }
    let mut end = budget;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// 文件名主干：`标题 - 作者 - 专辑`（缺失的段直接省略，专辑名里已含标题时也保留）。
pub(super) fn download_file_stem(title: &str, artist: &str, album: &str) -> String {
    let mut parts = vec![sanitize_component(title, "未知歌曲")];
    for raw in [artist, album] {
        let part = sanitize_component(raw, "");
        if !part.is_empty() {
            parts.push(part);
        }
    }
    let stem = truncate_bytes(&parts.join(" - "), STEM_BYTE_BUDGET);
    // 标题恰好是 CON/NUL/COM1 等保留设备名时 Windows 建不出文件。
    #[cfg(windows)]
    let stem = crate::win::filename::avoid_reserved_stem(stem);
    stem
}

/// 一次下载的目标位置：下载根目录 + 文件名主干（所有下载都直接落根目录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DownloadTarget {
    pub(super) dir: PathBuf,
    pub(super) base: String,
}

impl DownloadTarget {
    pub(super) fn file_path(&self, ext: &str) -> PathBuf {
        self.dir.join(format!("{}.{ext}", self.base))
    }

    /// Blocking-only lookup; called by the bounded status worker, never rendering.
    fn existing_file(&self) -> Option<PathBuf> {
        AUDIO_EXTENSIONS
            .iter()
            .map(|ext| self.file_path(ext))
            .find(|path| std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0))
    }
}

/// 下载请求：UI 侧决定落点，任务侧只负责取流与写标签。
#[derive(Debug, Clone)]
pub(super) struct DownloadRequest {
    pub(super) song_id: String,
    pub(super) level: AudioQuality,
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) album: String,
    pub(super) target: DownloadTarget,
}

/// 任务结束的通知（由 `DownloadManager::poll` 交给 UI 写日志）。
#[derive(Debug, Clone)]
pub(super) enum DownloadEvent {
    /// 排队中的任务真正开始写盘（先来后到，队列里可能有多个）。
    Started {
        title: String,
        level: AudioQuality,
    },
    Finished {
        title: String,
        path: PathBuf,
        level: String,
        file_type: String,
        tag_error: Option<String>,
    },
    Failed {
        title: String,
        error: String,
    },
    Cancelled {
        title: String,
    },
}

/// 任务结果。
#[derive(Debug, Clone)]
struct DownloadOutcome {
    pub(super) path: PathBuf,
    pub(super) level: String,
    pub(super) file_type: String,
    /// 标签/封面写入失败不影响音频落盘，单独报告。
    pub(super) tag_error: Option<String>,
}

#[derive(Debug, Clone)]
enum TaskError {
    Cancelled,
    Retryable(String),
    Failed(String),
}

fn download_error(zh: &str, en: &str, cause: impl Display) -> String {
    format!("{}: {cause}", status::localized(zh, en))
}

#[derive(Default)]
struct JobShared {
    cancelled: AtomicBool,
    cancel_waker: AtomicWaker,
    /// 队列里的任务真正轮到自己（开始写盘）时置位。
    started: AtomicBool,
    outcome: Mutex<Option<Result<DownloadOutcome, TaskError>>>,
}

impl JobShared {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel_waker.wake();
    }

    fn check_cancelled(&self) -> Result<(), TaskError> {
        if self.cancelled.load(Ordering::SeqCst) {
            Err(TaskError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// 每个 job 同时只有一个网络等待者。先注册再读标志，避免丢失取消唤醒。
    /// 不用于文件写入或阻塞标签任务：必须等写入者退出后才能清理临时文件。
    async fn cancellable<T>(&self, work: impl Future<Output = T>) -> Result<T, TaskError> {
        let mut work = std::pin::pin!(work);
        poll_fn(|cx| {
            self.cancel_waker.register(cx.waker());
            if self.cancelled.load(Ordering::SeqCst) {
                Poll::Ready(Err(TaskError::Cancelled))
            } else {
                work.as_mut().poll(cx).map(Ok)
            }
        })
        .await
    }
}

struct JobHandle {
    title: String,
    level: AudioQuality,
    cancelling: bool,
    start_reported: bool,
    shared: Arc<JobShared>,
}

/// 行内图标的预计算行：文件名与磁盘缓存 key 随列表一起生成一次，
/// 之后每帧只做一次 HashMap 查，不再重建 key。
#[derive(Debug, Clone)]
pub(super) struct DownloadRow {
    pub(super) song_id: String,
    pub(super) target: DownloadTarget,
    key: String,
}

impl DownloadRow {
    pub(super) fn new(song_id: String, target: DownloadTarget) -> Self {
        let key = target.dir.join(&target.base).display().to_string();
        Self {
            song_id,
            target,
            key,
        }
    }
}

/// 只缓存影响下载目标的元数据，不持有播放轨道、歌词或封面。
struct CurrentDownload {
    title: String,
    artist: String,
    album: String,
    row: DownloadRow,
}

/// 行内图标状态的 memo。
///
/// - `epoch`（列表代，下载根目录代）任一变化 → 重建行数据（做一次
///   `sanitize`/`join`）：两个计数器都可能落在相邻两次绘制之间，曾经把
///   两者异或折叠成一个 u64，同增且低位掩码相同时键不变，行数据陈旧
///   （图标错位、新行无图标），因此改为二元组逐项比较；
/// - `DownloadManager::version`（任务开始 / 结束 / 取消 / 磁盘缓存作废）变化 → 重算状态。
///
/// 两个都不变时每帧只做两次 u64 比较，行内取值是一次切片索引。
#[derive(Default)]
pub(super) struct DownloadRowCache {
    epoch: (u64, u64),
    initialized: bool,
    window: Range<usize>,
    rows: Vec<Option<DownloadRow>>,
    states: Vec<Option<DownloadState>>,
    states_version: u64,
}

impl DownloadRowCache {
    pub(super) fn refresh(
        &mut self,
        epoch: (u64, u64),
        window: Range<usize>,
        manager: &mut DownloadManager,
        build: impl FnOnce() -> Vec<Option<DownloadRow>>,
    ) {
        if self.window != window {
            self.window = window;
            self.initialized = false;
        }
        // 超高终端也必须容得下当前窗口及尚未返回的两个批次，避免互相驱逐。
        manager.disk_limit =
            DISK_CACHE_LIMIT.max(self.window.len().saturating_add(2 * DISK_BATCH_SIZE + 1));
        let version = manager.version();
        self.refresh_inner(epoch, version, build, |row| manager.state_of_row(row));
    }

    fn refresh_inner(
        &mut self,
        epoch: (u64, u64),
        version: u64,
        build: impl FnOnce() -> Vec<Option<DownloadRow>>,
        mut resolve: impl FnMut(&DownloadRow) -> DownloadState,
    ) {
        if !self.initialized || self.epoch != epoch {
            self.rows = build();
            self.epoch = epoch;
            self.initialized = true;
        } else if self.states_version == version {
            return;
        }
        self.states.clear();
        self.states
            .extend(self.rows.iter().map(|row| row.as_ref().map(&mut resolve)));
        self.states_version = version;
    }

    pub(super) fn state_at(&self, index: usize) -> Option<DownloadState> {
        self.states
            .get(index.checked_sub(self.window.start)?)
            .copied()
            .flatten()
    }
}

/// 队列消息：一次下载请求 + 它的结果槽。
struct DownloadMessage {
    request: DownloadRequest,
    shared: Arc<JobShared>,
}

/// 队列和完成通知总是属于同一代 worker。等待者被丢弃不会中断写盘。
struct DownloadWorker {
    tx: UnboundedSender<DownloadMessage>,
    done: oneshot::Receiver<()>,
}

type DiskLookupResult = (u64, Vec<(Arc<str>, bool)>);
type DiskLookupReceiver = std::sync::mpsc::Receiver<DiskLookupResult>;
///
/// 全局只有一个下载任务（`DownloadWorker`）：`enqueue` 只把请求塞进队列，
/// 队列按先来后到顺序执行——同一时刻最多一个在写盘，取消在途任务后下一个
/// 立刻顶上。队列排空后任务自己退出（空闲不留常驻 async 任务），
/// 下一次 `enqueue` 再起一个。进度与结果通过每个任务自己的 `JobShared` 回传。
pub(super) struct DownloadManager {
    /// 当前在途的下载任务；`None` 或已关闭 = 没有任务占着（下次按需现起）。
    worker: Option<DownloadWorker>,
    /// 起新任务时用的 API 句柄（`enqueue` 时刷新，保证带最新 cookie）。
    api: ApiState,
    jobs: HashMap<String, JobHandle>,
    /// `目标前缀 -> 是否已落盘`：避免每帧对每一行都 stat 磁盘。
    disk_cache: HashMap<Arc<str>, bool>,
    disk_order: VecDeque<Arc<str>>,
    disk_limit: usize,
    current: Option<CurrentDownload>,
    /// At most one 256-row blocking batch and one pending batch, never UI stat calls.
    disk_pending: HashMap<Arc<str>, DownloadTarget>,
    disk_lookup: Option<DiskLookupReceiver>,
    disk_epoch: u64,
    /// 任务表 / 磁盘缓存的变化计数：行内 memo 据此决定是否重算状态。
    version: u64,
}

impl DownloadManager {
    pub(super) fn new(api: ApiState) -> Self {
        Self {
            worker: None,
            api,
            jobs: HashMap::new(),
            disk_cache: HashMap::new(),
            disk_order: VecDeque::new(),
            disk_limit: DISK_CACHE_LIMIT,
            current: None,
            disk_pending: HashMap::new(),
            disk_lookup: None,
            disk_epoch: 0,
            version: 0,
        }
    }

    /// 任务表 / 磁盘缓存的变化计数（事件驱动 memo 的版本号）。
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    fn bump_version(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// 发起下载（进队列）；同一首歌已在队列 / 下载中时返回错误文案。
    pub(super) fn enqueue(
        &mut self,
        api: &ApiState,
        request: DownloadRequest,
    ) -> Result<(), String> {
        if let Some(job) = self.jobs.get(&request.song_id) {
            return Err(if job.cancelling {
                status::localized(
                    "正在取消上一任务，请稍候",
                    "Cancelling the previous download, please wait",
                )
            } else {
                status::localized("该歌曲已在下载中", "This song is already downloading")
            }
            .to_string());
        }

        match self.known_state_of(&request.song_id, &request.target) {
            None => {
                return Err(status::localized(
                    "正在检查下载文件，请稍候",
                    "Checking existing downloads, please wait",
                )
                .to_string());
            }
            Some(DownloadState::Done) => {
                return Err(
                    status::localized("该歌曲已下载", "Song already downloaded").to_string()
                );
            }
            Some(_) => {}
        }
        self.api = api.clone();
        let shared = Arc::new(JobShared::default());
        let song_id = request.song_id.clone();
        let key = request
            .target
            .dir
            .join(&request.target.base)
            .display()
            .to_string();
        let job = JobHandle {
            title: request.title.clone(),
            level: request.level,
            cancelling: false,
            start_reported: false,
            shared: shared.clone(),
        };
        // Dispatch is synchronous on this reactor: publish the job/version only
        // after successful queue admission. Failure leaves no permanent busy slot.
        self.dispatch(DownloadMessage { request, shared })?;
        self.jobs.insert(song_id, job);
        if self.disk_cache.remove(key.as_str()).is_some() {
            self.disk_order
                .retain(|entry| entry.as_ref() != key.as_str());
        }
        self.bump_version();
        Ok(())
    }

    /// 同一 reactor 上投递与空队列退出之间没有 await。旧接收端已退出时，
    /// 直接把未送达的消息交给新一代，不复用旧的完成通知。
    fn dispatch(&mut self, message: DownloadMessage) -> Result<(), String> {
        let message = if let Some(worker) = &self.worker {
            match worker.tx.unbounded_send(message) {
                Ok(()) => return Ok(()),
                Err(err) => err.into_inner(),
            }
        } else {
            message
        };
        let worker = DownloadWorker::start(self.api.clone(), download_task);
        worker.tx.unbounded_send(message).map_err(|_| {
            status::localized("下载任务未能启动", "The download task could not start").to_string()
        })?;
        self.worker = Some(worker);
        Ok(())
    }

    /// 不按图标活跃状态过滤：已经点过取消的任务仍可能持有写入句柄。
    /// 借用完成通知直到 worker 真正退出，中断等待后仍能继续排空同一代。
    pub(super) async fn shutdown(&mut self) {
        for job in self.jobs.values() {
            job.shared.cancel();
        }
        if let Some(worker) = &mut self.worker
            && (&mut worker.done).await.is_err()
        {
            status::error(status::localized(
                "下载任务异常退出",
                "Download worker exited unexpectedly",
            ));
        }
        self.worker = None;
        self.jobs.clear();
        self.bump_version();
    }

    /// 请求取消：立刻把图标恢复成"未下载"，任务退出前不允许对同一首歌再发起下载。
    pub(super) fn cancel(&mut self, song_id: &str) -> bool {
        let Some(job) = self.jobs.get_mut(song_id) else {
            return false;
        };
        job.cancelling = true;
        job.shared.cancel();
        // 图标由"下载中"变回"未下载"，memo 需要重算。
        self.bump_version();
        true
    }

    /// 是否有未取消的任务，用于高频重绘判定。
    pub(super) fn is_active(&self) -> bool {
        self.jobs.values().any(|job| !job.cancelling)
    }

    /// 该歌曲是否有在途任务（含正在取消的）。
    pub(super) fn is_busy(&self, song_id: &str) -> bool {
        self.jobs.contains_key(song_id)
    }

    /// 该歌曲是否处于可取消的下载中。
    pub(super) fn is_downloading(&self, song_id: &str) -> bool {
        self.jobs.get(song_id).is_some_and(|job| !job.cancelling)
    }

    /// 每帧搬运完成的任务。
    pub(super) fn poll(&mut self) -> Vec<DownloadEvent> {
        let mut events = Vec::new();
        self.poll_disk_status();

        // 队列里轮到自己开始写盘的任务：报一次"开始下载"（先来后到）。
        for job in self.jobs.values_mut() {
            if !job.start_reported && job.shared.started.load(Ordering::SeqCst) {
                job.start_reported = true;
                events.push(DownloadEvent::Started {
                    title: job.title.clone(),
                    level: job.level,
                });
            }
        }

        let finished: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.shared.outcome.lock().is_some())
            .map(|(song_id, _)| song_id.clone())
            .collect();

        for song_id in finished {
            let Some(job) = self.jobs.remove(&song_id) else {
                continue;
            };
            let Some(result) = job.shared.outcome.lock().take() else {
                continue;
            };
            // 任务离场（完成 / 失败 / 取消）都会让图标换态，memo 需要重算。
            self.bump_version();

            match result {
                Ok(outcome) => {
                    if let Some(parent) = outcome.path.parent() {
                        let stem = outcome
                            .path
                            .file_stem()
                            .map(|value| value.to_string_lossy().to_string())
                            .unwrap_or_default();
                        self.remember_disk(
                            Arc::from(parent.join(&stem).display().to_string()),
                            true,
                        );
                    }
                    events.push(DownloadEvent::Finished {
                        title: job.title,
                        path: outcome.path,
                        level: outcome.level,
                        file_type: outcome.file_type,
                        tag_error: outcome.tag_error,
                    });
                }
                Err(TaskError::Cancelled) => {
                    events.push(DownloadEvent::Cancelled { title: job.title })
                }
                Err(TaskError::Failed(error) | TaskError::Retryable(error)) => {
                    events.push(DownloadEvent::Failed {
                        title: job.title,
                        error,
                    })
                }
            }
        }

        events
    }

    /// 一首歌的歌词和封面更新不改变下载目标；同 ID 的标题修正则必须重建。
    pub(super) fn current_state(
        &mut self,
        root: &Path,
        song_id: &str,
        title: &str,
        artist: &str,
        album: &str,
    ) -> DownloadState {
        let current = self
            .current
            .take()
            .filter(|cached| {
                cached.row.song_id == song_id
                    && cached.row.target.dir == root
                    && cached.title == title
                    && cached.artist == artist
                    && cached.album == album
            })
            .unwrap_or_else(|| CurrentDownload {
                title: title.to_owned(),
                artist: artist.to_owned(),
                album: album.to_owned(),
                row: DownloadRow::new(
                    song_id.to_owned(),
                    DownloadTarget {
                        dir: root.to_path_buf(),
                        base: download_file_stem(title, artist, album),
                    },
                ),
            });
        let state = self.state_of_row(&current.row);
        self.current = Some(current);
        state
    }

    /// `None` means a bounded background disk lookup is pending, not an absent file.
    pub(super) fn known_state_of(
        &mut self,
        song_id: &str,
        target: &DownloadTarget,
    ) -> Option<DownloadState> {
        let key = target.dir.join(&target.base).display().to_string();
        self.state_of_key(song_id, &key, target)
    }

    /// 用预计算行查状态：key 不重建，命中缓存时零分配。
    fn state_of_row(&mut self, row: &DownloadRow) -> DownloadState {
        self.state_of_key(&row.song_id, &row.key, &row.target)
            .unwrap_or(DownloadState::NotDownloaded)
    }

    fn state_of_key(
        &mut self,
        song_id: &str,
        key: &str,
        target: &DownloadTarget,
    ) -> Option<DownloadState> {
        if let Some(job) = self.jobs.get(song_id) {
            return Some(if job.cancelling {
                DownloadState::NotDownloaded
            } else {
                DownloadState::Downloading
            });
        }

        if let Some(done) = self.disk_cache.get(key) {
            return Some(if *done {
                DownloadState::Done
            } else {
                DownloadState::NotDownloaded
            });
        }

        if self.disk_pending.len() < DISK_BATCH_SIZE && !self.disk_pending.contains_key(key) {
            self.disk_pending.insert(Arc::from(key), target.clone());
        }
        None
    }

    /// 增量淘汰最早的条目，不因加入一个批次而使整个窗口失效。
    fn remember_disk(&mut self, key: Arc<str>, done: bool) {
        if let Some(known) = self.disk_cache.get_mut(&key) {
            // 下载完成比在途的旧磁盘查询更权威。
            *known |= done;
            return;
        }
        while self.disk_cache.len() >= self.disk_limit {
            let Some(oldest) = self.disk_order.pop_front() else {
                break;
            };
            self.disk_cache.remove(&oldest);
        }
        self.disk_order.push_back(Arc::clone(&key));
        self.disk_cache.insert(key, done);
    }

    fn poll_disk_status(&mut self) {
        let result = self.disk_lookup.as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok((epoch, rows))) => {
                self.disk_lookup = None;
                if epoch == self.disk_epoch {
                    for (key, done) in rows {
                        self.disk_pending.remove(&key);
                        self.remember_disk(key, done);
                    }
                    self.bump_version();
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.disk_lookup = None;
                self.bump_version();
            }
            _ => {}
        }
        if self.disk_lookup.is_none() && !self.disk_pending.is_empty() {
            let pending = std::mem::take(&mut self.disk_pending);
            let epoch = self.disk_epoch;
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            self.disk_lookup = Some(rx);
            compio::runtime::spawn_blocking(move || {
                let rows = pending
                    .into_iter()
                    .map(|(key, target)| (key, target.existing_file().is_some()))
                    .collect();
                let _ = tx.send((epoch, rows));
            })
            .detach();
        }
    }

    /// 下载根目录变化（设置里改了路径）后作废磁盘缓存。
    pub(super) fn clear_disk_cache(&mut self) {
        self.disk_cache.clear();
        self.disk_order.clear();
        self.current = None;
        self.disk_pending.clear();
        self.disk_epoch = self.disk_epoch.wrapping_add(1);
        self.bump_version();
    }
}

impl DownloadWorker {
    /// 顺序消费；上一首的传输、标签和清理都结束后才取下一首，队列空即退出。
    fn start(
        mut api: ApiState,
        mut run: impl AsyncFnMut(
            &mut ApiState,
            DownloadRequest,
            &Arc<JobShared>,
        ) -> Result<DownloadOutcome, TaskError>
        + 'static,
    ) -> Self {
        let (tx, mut rx) = unbounded::<DownloadMessage>();
        let (finished, done) = oneshot::channel();
        launch(async move {
            while let Ok(DownloadMessage { request, shared }) = rx.try_recv() {
                let result = if shared.cancelled.load(Ordering::SeqCst) {
                    Err(TaskError::Cancelled)
                } else {
                    shared.started.store(true, Ordering::SeqCst);
                    run(&mut api, request, &shared).await
                };
                *shared.outcome.lock() = Some(result);
            }
            drop(rx);
            let _ = finished.send(());
        });
        Self { tx, done }
    }
}

/// 独占创建成功后才获得清理权；旧实例、PID 复用和遗留文件都只会使本次换名。
async fn create_part(dir: &Path) -> Result<(TempPath, compio::fs::File), TaskError> {
    static NEXT_PART: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT_PART.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".cnmplayer-{}-{id}.part", std::process::id()));
        let mut part = TempPath::try_from_path(path).map_err(|err| {
            TaskError::Failed(download_error(
                "无效的下载临时路径",
                "Invalid temporary download path",
                err,
            ))
        })?;
        part.disable_cleanup(true);
        match compio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&part)
            .await
        {
            Ok(file) => {
                part.disable_cleanup(false);
                return Ok((part, file));
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(TaskError::Failed(download_error(
                    "创建下载临时文件失败",
                    "Could not create download temporary file",
                    err,
                )));
            }
        }
    }
}

async fn remove_part(mut path: TempPath) {
    let result = compio::fs::remove_file(&path).await;
    path.disable_cleanup(true);
    if let Err(err) = result
        && err.kind() != ErrorKind::NotFound
    {
        status::error(format!(
            "{}: {}: {err}",
            status::localized(
                "清理下载临时文件失败",
                "Could not remove download temporary file",
            ),
            path.display()
        ));
    }
}

/// 每次尝试都从零写入一个新文件，绝不把重试响应拼到前一次的半成品后面。
async fn download_part(
    dir: &Path,
    shared: &JobShared,
    mut transfer: impl AsyncFnMut(&compio::fs::File) -> Result<(), TaskError>,
) -> Result<TempPath, TaskError> {
    let mut attempts_left = DOWNLOAD_ATTEMPTS;
    loop {
        shared.check_cancelled()?;
        let (path, file) = create_part(dir).await?;
        let result = transfer(&file).await;
        let closed = file.close().await.map_err(|err| {
            TaskError::Failed(download_error(
                "关闭下载临时文件失败",
                "Could not close download temporary file",
                err,
            ))
        });
        let Err(err) = shared.check_cancelled().and(closed).and(result) else {
            return Ok(path);
        };
        remove_part(path).await;
        attempts_left -= 1;
        if attempts_left == 0 || !matches!(err, TaskError::Retryable(_)) {
            return Err(err);
        }
    }
}

/// 写标签和无覆盖发布共用一个阻塞任务。即使等待方被丢弃，也由写入者
/// 持有临时路径，直到标签文件句柄关闭后才清理或发布。
async fn publish_part(
    source: TempPath,
    destination: PathBuf,
    shared: Arc<JobShared>,
    write_tags: impl FnOnce(&Path) -> Result<()> + Send + 'static,
) -> Result<(PathBuf, Option<String>), TaskError> {
    compio::runtime::spawn_blocking(move || {
        shared.check_cancelled()?;
        let tag_error = write_tags(&source).err().map(|err| err.to_string());
        shared.check_cancelled()?;
        source.persist_noclobber(&destination).map_err(|err| {
            let message = if err.error.kind() == ErrorKind::AlreadyExists {
                status::localized(
                    "目标文件已存在，未覆盖",
                    "Destination already exists; not overwritten",
                )
            } else {
                status::localized("保存下载文件失败", "Could not publish the download")
            };
            TaskError::Failed(format!(
                "{message}: {}: {}",
                destination.display(),
                err.error
            ))
        })?;
        Ok((destination, tag_error))
    })
    .await
    .map_err(|_| {
        TaskError::Failed(
            status::localized(
                "发布下载文件的任务异常退出",
                "Download publication task exited unexpectedly",
            )
            .to_owned(),
        )
    })?
}

/// 取链 → 独占临时文件 → 标签/封面 → 原子发布。
async fn download_task(
    api: &mut ApiState,
    request: DownloadRequest,
    shared: &Arc<JobShared>,
) -> Result<DownloadOutcome, TaskError> {
    let source = shared
        .cancellable(compio::time::timeout(
            NET_PHASE_TIMEOUT,
            api.audio_download_url(&request.song_id, request.level.as_api_level()),
        ))
        .await?
        .map_err(|_| {
            TaskError::Failed(
                status::localized("获取下载链接超时", "Timed out obtaining the download URL")
                    .to_owned(),
            )
        })?
        .map_err(|err| {
            TaskError::Failed(download_error(
                "获取下载链接失败",
                "Could not obtain the download URL",
                err,
            ))
        })?;
    shared.check_cancelled()?;
    compio::fs::create_dir_all(&request.target.dir)
        .await
        .map_err(|err| {
            TaskError::Failed(download_error(
                "创建下载目录失败",
                "Could not create download directory",
                err,
            ))
        })?;
    let ext = normalize_extension(&source.file_type);
    let part = download_part(&request.target.dir, shared, async |file| {
        stream_to_file(api, &source.url, file, shared).await
    })
    .await?;
    let (path, tag_error) = tag_and_publish(api, &request, part, ext, shared).await?;
    Ok(DownloadOutcome {
        path,
        level: source.level,
        file_type: ext.to_string(),
        tag_error,
    })
}

/// 一个非空块一个独立的空闲期限，空块不算进展。
async fn next_body_chunk<B: AsRef<[u8]>, E: Display>(
    stream: &mut (impl Stream<Item = Result<B, E>> + Unpin),
    shared: &JobShared,
    idle: Duration,
) -> Result<Option<B>, TaskError> {
    let start = Instant::now();
    let stalled = || {
        TaskError::Retryable(format!(
            "{} ({}s)",
            status::localized("下载正文无进展，等待超时", "Download body stalled"),
            idle.as_secs(),
        ))
    };
    loop {
        shared.check_cancelled()?;
        let remaining = idle.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(stalled());
        }
        let item = shared
            .cancellable(compio::time::timeout(remaining, stream.next()))
            .await?
            .map_err(|_| stalled())?;
        match item {
            Some(Ok(chunk)) if chunk.as_ref().is_empty() => continue,
            Some(Ok(chunk)) => return Ok(Some(chunk)),
            Some(Err(err)) => {
                return Err(TaskError::Retryable(download_error(
                    "读取下载正文失败",
                    "Could not read download body",
                    err,
                )));
            }
            None => return Ok(None),
        }
    }
}

/// 写入已经独占打开的文件；调用者负责关闭和清理。
async fn stream_to_file(
    api: &ApiState,
    url: &str,
    file: &compio::fs::File,
    shared: &JobShared,
) -> Result<(), TaskError> {
    let mut request = api.http_client().get(url).map_err(|err| {
        TaskError::Failed(download_error(
            "创建下载请求失败",
            "Could not build download request",
            err,
        ))
    })?;
    if let Some(cookie) = api.session_cookie() {
        request = request.header("Cookie", cookie).map_err(|err| {
            TaskError::Failed(download_error(
                "设置下载认证信息失败",
                "Could not set download authentication",
                err,
            ))
        })?;
    }
    request = request
        .header("Accept-Encoding", "identity")
        .map_err(|err| {
            TaskError::Failed(download_error(
                "设置下载编码失败",
                "Could not set download encoding",
                err,
            ))
        })?;
    let response = shared
        .cancellable(compio::time::timeout(NET_PHASE_TIMEOUT, request.send()))
        .await?
        .map_err(|_| {
            TaskError::Retryable(
                status::localized(
                    "等待下载响应超时",
                    "Timed out waiting for the download response",
                )
                .to_owned(),
            )
        })?
        .map_err(|err| {
            TaskError::Retryable(download_error(
                "下载请求失败",
                "Download request failed",
                err,
            ))
        })?;
    let response = crate::app::api::error_for_status(response).map_err(|err| {
        TaskError::Failed(download_error(
            "下载服务器返回错误",
            "Download server returned an error",
            err,
        ))
    })?;
    let expected = response.content_length();
    let mut downloaded = 0u64;
    let mut cursor = Cursor::new(file);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = next_body_chunk(&mut stream, shared, BODY_IDLE_TIMEOUT).await? {
        let next = downloaded.checked_add(chunk.len() as u64).ok_or_else(|| {
            TaskError::Failed(
                status::localized("下载长度溢出", "Download length overflow").to_owned(),
            )
        })?;
        if expected.is_some_and(|total| next > total) {
            return Err(TaskError::Failed(
                status::localized(
                    "下载内容超过 Content-Length",
                    "Download exceeds Content-Length",
                )
                .to_owned(),
            ));
        }
        cursor.write_all(chunk).await.0.map_err(|err| {
            TaskError::Failed(download_error(
                "写入下载文件失败",
                "Could not write download file",
                err,
            ))
        })?;
        downloaded = next;
    }
    if downloaded == 0 || expected.is_some_and(|total| downloaded != total) {
        return Err(TaskError::Retryable(
            status::localized(
                "下载内容为空或 Content-Length 不符",
                "Download is empty or does not match Content-Length",
            )
            .to_owned(),
        ));
    }
    cursor.flush().await.map_err(|err| {
        TaskError::Failed(download_error(
            "刷新下载文件失败",
            "Could not flush download file",
            err,
        ))
    })?;
    Ok(())
}

/// 网络等待可中止，写标签与发布则必须等阻塞线程释放文件。
async fn tag_and_publish(
    api: &ApiState,
    request: &DownloadRequest,
    part: TempPath,
    extension: &'static str,
    shared: &Arc<JobShared>,
) -> Result<(PathBuf, Option<String>), TaskError> {
    let Ok(result) = shared
        .cancellable(compio::time::timeout(NET_PHASE_TIMEOUT, async {
            let metadata = fetch_song_metadata(api, request).await;
            let lyrics = fetch_lyrics(api, &request.song_id).await;
            let cover = match metadata.album_cover_url.as_deref() {
                // Embed the original artwork; the playback path uses a 500px URL.
                Some(url) => api.fetch_original_cover_bytes(url).await.ok(),
                None => None,
            };
            (metadata, lyrics, cover)
        }))
        .await
    else {
        remove_part(part).await;
        return Err(TaskError::Cancelled);
    };
    publish_part(
        part,
        request.target.file_path(extension),
        Arc::clone(shared),
        move |path| {
            let (metadata, lyrics, cover) = result.map_err(|_| {
                anyhow::anyhow!(status::localized(
                    "元数据获取超时（音频文件已保留）",
                    "Metadata fetch timed out (audio file kept)"
                ))
            })?;
            write_tags_blocking(
                path,
                extension,
                &metadata,
                cover.as_deref(),
                lyrics.as_deref(),
            )
        },
    )
    .await
}

/// 歌曲详情里的元数据（拿不到就回落到请求里带的展示字段）。
struct SongMetadata {
    title: String,
    artists: String,
    album: String,
    album_cover_url: Option<String>,
    track_number: Option<u32>,
    date: Option<String>,
}

async fn fetch_song_metadata(api: &ApiState, request: &DownloadRequest) -> SongMetadata {
    let mut metadata = SongMetadata {
        title: request.title.clone(),
        artists: request.artist.clone(),
        album: request.album.clone(),
        album_cover_url: None,
        track_number: None,
        date: None,
    };

    let mut api = api.clone();
    let Ok(response) = api.song_detail(&request.song_id).await else {
        return metadata;
    };
    let Some(song) = response.body.pointer("/songs/0") else {
        return metadata;
    };

    if let Some(name) = song.get("name").and_then(|value| value.as_str())
        && !name.trim().is_empty()
    {
        metadata.title = name.to_string();
    }
    let artists = song
        .get("ar")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(|value| value.as_str()))
                .filter(|name| !name.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default();
    if !artists.is_empty() {
        metadata.artists = artists;
    }
    if let Some(album) = song.pointer("/al/name").and_then(|value| value.as_str())
        && !album.trim().is_empty()
    {
        metadata.album = album.to_string();
    }
    metadata.album_cover_url = song
        .pointer("/al/picUrl")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    metadata.track_number = song
        .get("no")
        .and_then(|value| value.as_u64())
        .filter(|value| *value > 0)
        .map(|value| value as u32);
    metadata.date = song
        .get("publishTime")
        .and_then(|value| value.as_i64())
        .and_then(civil_date_from_unix_ms);

    metadata
}

/// 歌词：拿不到（纯音乐）就返回 `None`，不写空标签。
async fn fetch_lyrics(api: &ApiState, song_id: &str) -> Option<String> {
    let mut api = api.clone();
    let read_lrc = |response: cria::ApiResponse| {
        response
            .body
            .pointer("/lrc/lyric")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_string()
    };

    if let Ok(response) = api.lyric_new(song_id).await {
        let lyric = read_lrc(response);
        if !lyric.is_empty() {
            return Some(lyric);
        }
    }

    let response = api.lyric(song_id).await.ok()?;
    let lyric = read_lrc(response);
    if lyric.is_empty() { None } else { Some(lyric) }
}

/// `type` 字段归一化：只认 mp3/flac，其余（含空）按 mp3。
fn normalize_extension(file_type: &str) -> &'static str {
    match file_type.trim().to_ascii_lowercase().as_str() {
        "flac" => "flac",
        _ => "mp3",
    }
}

/// 写标签：标题/作者/专辑/曲目号/日期/歌词/内嵌封面（ID3v2 与 Vorbis Comment 都走这一套）。
fn write_tags_blocking(
    path: &Path,
    extension: &str,
    metadata: &SongMetadata,
    cover: Option<&[u8]>,
    lyrics: Option<&str>,
) -> Result<()> {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};

    // The temporary filename ends in `.part`; use the downloaded container explicitly.
    let tag_type = match extension {
        "flac" => TagType::VorbisComments,
        _ => TagType::Id3v2,
    };

    let mut tag = Tag::new(tag_type);
    tag.set_title(metadata.title.clone());
    tag.set_artist(metadata.artists.clone());
    tag.set_album(metadata.album.clone());
    if let Some(track) = metadata.track_number {
        tag.set_track(track);
    }
    if let Some(date) = metadata.date.as_deref() {
        tag.insert_text(ItemKey::RecordingDate, date.to_string());
    }
    if let Some(lyrics) = lyrics {
        tag.insert_text(ItemKey::UnsyncLyrics, lyrics.to_string());
    }

    if let Some(bytes) = cover {
        let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
            MimeType::Png
        } else {
            MimeType::Jpeg
        };
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(
            Picture::unchecked(bytes.to_vec())
                .pic_type(PictureType::CoverFront)
                .mime_type(mime)
                .build(),
        );
    }

    tag.save_to_path(path, WriteOptions::default())
        .with_context(|| {
            format!(
                "{}: {}",
                status::localized("保存标签失败", "Could not save tags"),
                path.display()
            )
        })?;
    Ok(())
}

/// `publishTime`（毫秒）→ `YYYY-MM-DD`；越界或非法值返回 `None`。
fn civil_date_from_unix_ms(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let days = ms.div_euclid(86_400_000);
    // Howard Hinnant 的 civil_from_days。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    if !(1000..=9999).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

#[cfg(test)]
mod tests;
