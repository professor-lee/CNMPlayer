impl DownloadRow {
    pub(in crate::app) fn key(&self) -> &str {
        &self.key
    }
}

use super::super::api::ApiState;
use super::super::download::DownloadManager;
use super::super::download::DownloadPathChoice;
use super::super::download::DownloadPathError;
use super::super::download::DownloadRequest;
use super::super::download::DownloadRow;
use super::super::download::DownloadRowCache;
use super::super::download::DownloadState;
use super::super::download::DownloadTarget;
use super::super::download::STEM_BYTE_BUDGET;
use super::super::download::civil_date_from_unix_ms;
use super::super::download::download_file_stem;
use super::super::download::parse_download_path;
use super::super::download::resolve_download_root;
use super::super::download::state_glyph;
use super::DownloadEvent;
use super::DownloadOutcome;
use super::DownloadWorker;
use super::JobShared;
use super::TaskError;
use super::create_part;
use super::download_part;
use super::next_body_chunk;
use super::publish_part;
use super::remove_part;
use crate::data::config::AudioQuality;
use crate::data::icons::UiIcons;
use compio::io::AsyncWriteExt;
use futures::FutureExt;
use futures::StreamExt;
use futures::channel::oneshot;
use std::io::Cursor;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[compio::test]
async fn row_status_is_loaded_by_poll_and_invalidated_after_root_change() {
    let directory =
        std::env::temp_dir().join(format!("cnmplayer-download-status-{}", std::process::id()));
    compio::fs::create_dir_all(&directory).await.unwrap();
    let target = DownloadTarget {
        dir: directory.clone(),
        base: "song".to_string(),
    };
    compio::fs::write(target.file_path("mp3"), b"audio".to_vec())
        .await
        .0
        .unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api.clone());
    let row = DownloadRow::new("42".to_string(), target.clone());
    assert_eq!(
        manager.state_of_row(&row),
        DownloadState::NotDownloaded,
        "render-time lookup must not stat an uncached row"
    );
    let request = DownloadRequest {
        song_id: "42".to_string(),
        level: AudioQuality::Exhigh,
        title: "song".to_string(),
        artist: String::new(),
        album: String::new(),
        target: target.clone(),
    };
    let initial_version = manager.version();
    // Deliberately do not poll: the lookup stays unresolved deterministically.
    assert_eq!(manager.known_state_of("42", &target), None);
    assert!(manager.enqueue(&api, request.clone()).is_err());
    assert!(
        !manager.is_busy("42"),
        "pending lookup must not admit a download job"
    );
    assert_eq!(manager.version(), initial_version);
    assert_eq!(
        compio::fs::read(target.file_path("mp3")).await.unwrap(),
        b"audio"
    );
    compio::time::timeout(Duration::from_secs(5), async {
        while manager.state_of_row(&row) != DownloadState::Done {
            manager.poll();
            compio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        manager.known_state_of("42", &target),
        Some(DownloadState::Done)
    );
    assert!(manager.enqueue(&api, request).is_err());
    assert!(!manager.is_busy("42"));
    assert_eq!(
        compio::fs::read(target.file_path("mp3")).await.unwrap(),
        b"audio"
    );
    compio::fs::remove_file(target.file_path("mp3"))
        .await
        .unwrap();
    manager.clear_disk_cache();
    let version = manager.version();
    assert_eq!(manager.state_of_row(&row), DownloadState::NotDownloaded);
    compio::time::timeout(Duration::from_secs(5), async {
        while manager.version() == version {
            manager.poll();
            compio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(manager.state_of_row(&row), DownloadState::NotDownloaded);
    compio::runtime::spawn_blocking(move || std::fs::remove_dir_all(directory))
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn stem_skips_missing_parts() {
    assert_eq!(
        download_file_stem("歌名", "作者", "专辑"),
        "歌名 - 作者 - 专辑"
    );
    assert_eq!(download_file_stem("歌名", "作者", ""), "歌名 - 作者");
    assert_eq!(download_file_stem("歌名", "", ""), "歌名");
    assert_eq!(download_file_stem("  ", "", ""), "未知歌曲");
}

#[test]
fn stem_strips_path_separators_and_controls() {
    // 路径分隔符换 `-`（比直接吞掉可读），非法字符丢掉，控制字符丢掉。
    let stem = download_file_stem("a/b:c*d", "AC/DC", "g\nh");
    assert_eq!(stem, "a-b-cd - AC-DC - gh");
}

#[test]
fn stem_collapses_repeated_spaces() {
    assert_eq!(
        download_file_stem("Title", "Woodkid   /   Connelly", "Album"),
        "Title - Woodkid - Connelly - Album"
    );
}

/// 回归：NAME_MAX 是 255 **字节**，CJK 每字 3 字节——按字符数截断
/// 挡不住上限（长标题曾必然 ENAMETOOLONG、整首下载固定失败）。
#[test]
fn stem_respects_the_byte_budget_of_name_max() {
    let long_cjk: String = "歌".repeat(150);
    for (title, artist, album) in [
        (long_cjk.as_str(), "", ""),
        (long_cjk.as_str(), long_cjk.as_str(), long_cjk.as_str()),
        ("T", long_cjk.as_str(), long_cjk.as_str()),
    ] {
        let stem = download_file_stem(title, artist, album);
        assert!(
            stem.len() <= STEM_BYTE_BUDGET,
            "主干 {len} 字节应 ≤ {STEM_BYTE_BUDGET}",
            len = stem.len()
        );
        let path = format!("{stem}.flac.part");
        assert!(path.len() < 255, "含 .flac.part 后仍须 <255 字节");
    }

    // 截断必须落在字符边界上（结果仍是合法 UTF-8，且是原串前缀）。
    let stem = download_file_stem(&long_cjk, &long_cjk, &long_cjk);
    let joined = format!("{long_cjk} - {long_cjk} - {long_cjk}");
    assert!(joined.starts_with(&stem));

    // 常规名字不受影响。
    assert_eq!(
        download_file_stem("歌名", "作者", "专辑"),
        "歌名 - 作者 - 专辑"
    );
}

#[test]
fn civil_date_matches_known_timestamps() {
    assert_eq!(civil_date_from_unix_ms(0), None);
    assert_eq!(
        civil_date_from_unix_ms(1_600_000_000_000).as_deref(),
        Some("2020-09-13")
    );
    assert_eq!(
        civil_date_from_unix_ms(1_700_000_000_000).as_deref(),
        Some("2023-11-14")
    );
}

#[test]
fn target_paths_use_the_selected_extension() {
    let target = DownloadTarget {
        dir: PathBuf::from("/tmp/cnm"),
        base: "A - B".to_string(),
    };
    assert_eq!(
        target.file_path("flac"),
        PathBuf::from("/tmp/cnm/A - B.flac")
    );
    assert_eq!(target.file_path("mp3"), PathBuf::from("/tmp/cnm/A - B.mp3"));
}

#[test]
fn state_glyph_uses_the_fixed_nerd_font_set() {
    let icons = UiIcons::new();
    let phase = Duration::ZERO;
    assert_eq!(state_glyph(DownloadState::Done, phase, icons), '\u{f00c}');
    assert_eq!(
        state_glyph(DownloadState::Downloading, phase, icons),
        '\u{280b}'
    );
}

/// 预计算行的 key 必须与 `known_state_of` 内部构造的一致（否则磁盘缓存查不到）。
#[test]
fn row_key_matches_the_manager_key() {
    let target = DownloadTarget {
        dir: PathBuf::from("/tmp/cnm"),
        base: "A - B".to_string(),
    };
    let row = DownloadRow::new("42".to_string(), target.clone());
    assert_eq!(
        row.key(),
        target.dir.join(&target.base).display().to_string()
    );
}

/// memo 只在"列表代变化"时重建行数据、只在"任务版本变化"时重算状态。
#[test]
fn row_cache_rebuilds_only_on_epoch_and_version_changes() {
    use std::cell::Cell;

    fn refresh(
        cache: &mut DownloadRowCache,
        epoch: (u64, u64),
        version: u64,
        builds: &Cell<u32>,
        resolves: &Cell<u32>,
    ) {
        cache.refresh_inner(
            epoch,
            version,
            || {
                builds.set(builds.get() + 1);
                vec![Some(DownloadRow::new(
                    "1".to_string(),
                    DownloadTarget {
                        dir: PathBuf::from("/tmp/cnm"),
                        base: "A".to_string(),
                    },
                ))]
            },
            |_row| {
                resolves.set(resolves.get() + 1);
                DownloadState::NotDownloaded
            },
        );
    }

    let mut cache = DownloadRowCache::default();
    let builds = Cell::new(0);
    let resolves = Cell::new(0);

    refresh(&mut cache, (1, 0), 7, &builds, &resolves);
    assert_eq!((builds.get(), resolves.get()), (1, 1));
    assert_eq!(cache.state_at(0), Some(DownloadState::NotDownloaded));

    // 同代同版本：什么都不做。
    refresh(&mut cache, (1, 0), 7, &builds, &resolves);
    assert_eq!((builds.get(), resolves.get()), (1, 1), "不该重建/重算");

    // 任务事件（版本 +1）：只重算状态。
    refresh(&mut cache, (1, 0), 8, &builds, &resolves);
    assert_eq!((builds.get(), resolves.get()), (1, 2), "只重算状态");

    // 换列表（代 +1）：重建行数据并重算状态。
    refresh(&mut cache, (2, 0), 8, &builds, &resolves);
    assert_eq!((builds.get(), resolves.get()), (2, 3), "换列表要重建行数据");

    // 回归：两个计数器同时 +1。旧实现把两者异或折叠成一个 u64，
    // 2^0 == 3^1 == 2，键不变 → 行数据陈旧（图标错位）；二元组必须照常重建。
    refresh(&mut cache, (3, 1), 8, &builds, &resolves);
    assert_eq!(
        (builds.get(), resolves.get()),
        (3, 4),
        "列表代与根目录代同增时必须重建行数据"
    );

    assert_eq!(cache.state_at(9), None, "越界行没有图标");
}

#[test]
fn parse_rejects_relative_paths() {
    assert_eq!(
        parse_download_path("relative/dir"),
        Err(DownloadPathError::NotAbsolute)
    );
    assert_eq!(
        parse_download_path("  相对/路径  "),
        Err(DownloadPathError::NotAbsolute)
    );
}

/// 留空 = 按需求回填成 `Null`（禁用下载），不是"保留旧值"。
#[test]
fn empty_path_falls_back_to_null() {
    assert_eq!(parse_download_path(""), Ok(DownloadPathChoice::Disabled));
    assert_eq!(
        parse_download_path("   \t "),
        Ok(DownloadPathChoice::Disabled)
    );
}

/// `Null` 是"显式禁用下载"的哨兵：解析成 Disabled，解析根目录得到 None。
#[test]
fn null_path_disables_downloads() {
    assert_eq!(
        parse_download_path("Null"),
        Ok(DownloadPathChoice::Disabled)
    );
    assert_eq!(
        parse_download_path("  null  "),
        Ok(DownloadPathChoice::Disabled)
    );
    assert_eq!(
        parse_download_path("NULL"),
        Ok(DownloadPathChoice::Disabled)
    );
    assert_eq!(
        parse_download_path("Nullx"),
        Err(DownloadPathError::NotAbsolute)
    );
    for raw in ["", " \t ", "Null", " null ", "relative/dir"] {
        assert_eq!(resolve_download_root(Some(raw)), None);
    }
    let absolute = std::env::temp_dir();
    assert_eq!(resolve_download_root(absolute.to_str()), Some(absolute));
}

fn test_directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cnmplayer-download-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[compio::test]
async fn competing_writers_publish_once_and_remove_only_their_own_parts() {
    let dir = test_directory("publish");
    let final_path = dir.join("song.mp3");
    let other = dir.join("song.flac");
    let legacy = dir.join("song.mp3.part");
    std::fs::write(&other, b"other").unwrap();
    std::fs::write(&legacy, b"legacy").unwrap();
    let (first, file) = create_part(&dir).await.unwrap();
    Cursor::new(&file)
        .write_all(b"first".to_vec())
        .await
        .0
        .unwrap();
    file.close().await.unwrap();
    let (second, file) = create_part(&dir).await.unwrap();
    Cursor::new(&file)
        .write_all(b"second".to_vec())
        .await
        .0
        .unwrap();
    file.close().await.unwrap();
    let first_path = first.to_path_buf();
    let second_path = second.to_path_buf();
    assert_ne!(first_path, second_path);
    let (winner, error) = publish_part(
        first,
        final_path.clone(),
        Arc::new(JobShared::default()),
        |_| anyhow::bail!("tag error"),
    )
    .await
    .unwrap();
    assert_eq!(error.as_deref(), Some("tag error"));
    assert!(!first_path.exists());
    assert_eq!(std::fs::read(&second_path).unwrap(), b"second");
    assert!(matches!(
        publish_part(
            second,
            final_path.clone(),
            Arc::new(JobShared::default()),
            |path| Ok(std::fs::write(path, b"second tagged")?),
        )
        .await,
        Err(TaskError::Failed(_))
    ));
    assert_eq!(winner, final_path);
    assert_eq!(std::fs::read(&winner).unwrap(), b"first");
    assert!(!second_path.exists());
    assert_eq!(std::fs::read(&other).unwrap(), b"other");
    assert_eq!(std::fs::read(&legacy).unwrap(), b"legacy");
    std::fs::remove_dir_all(dir).unwrap();
}

#[compio::test]
async fn late_user_file_and_cancel_before_publication_are_preserved() {
    let dir = test_directory("late-target");
    let destination = dir.join("song.mp3");
    let (part, file) = create_part(&dir).await.unwrap();
    file.close().await.unwrap();
    let part_path = part.to_path_buf();
    std::fs::write(&destination, b"user file").unwrap();
    assert!(matches!(
        publish_part(
            part,
            destination.clone(),
            Arc::new(JobShared::default()),
            |path| Ok(std::fs::write(path, b"tagged")?),
        )
        .await,
        Err(TaskError::Failed(_))
    ));
    assert_eq!(std::fs::read(&destination).unwrap(), b"user file");
    assert!(!part_path.exists());
    let (part, file) = create_part(&dir).await.unwrap();
    file.close().await.unwrap();
    let part_path = part.to_path_buf();
    let shared = Arc::new(JobShared::default());
    shared.cancel();
    let cancelled = dir.join("cancelled.flac");
    assert!(matches!(
        publish_part(part, cancelled.clone(), shared, |_| panic!(
            "cancelled before tags"
        ))
        .await,
        Err(TaskError::Cancelled)
    ));
    assert!(!cancelled.exists());
    assert!(!part_path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[compio::test]
async fn retry_discards_partial_bytes_and_stops_after_the_limit() {
    let dir = test_directory("retry");
    let shared = JobShared::default();
    let mut attempts = 0;
    let path = download_part(&dir, &shared, async |file| {
        attempts += 1;
        let data = if attempts == 1 {
            b"old incomplete".to_vec()
        } else {
            b"new".to_vec()
        };
        Cursor::new(file).write_all(data).await.0.unwrap();
        if attempts == 1 {
            Err(TaskError::Retryable("interrupted".into()))
        } else {
            Ok(())
        }
    })
    .await
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    remove_part(path).await;
    attempts = 0;
    let outcome = download_part(&dir, &shared, async |_file| {
        attempts += 1;
        let mut body = futures::stream::pending::<std::io::Result<Vec<u8>>>();
        next_body_chunk(&mut body, &shared, Duration::from_millis(2)).await?;
        Ok(())
    })
    .await;
    assert!(matches!(outcome, Err(TaskError::Retryable(_))));
    assert_eq!(attempts, 3);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir(dir).unwrap();
}

#[compio::test]
async fn cancellation_wakes_pending_body_without_retry_or_foreign_cleanup() {
    let dir = test_directory("cancel");
    let (foreign, file) = create_part(&dir).await.unwrap();
    file.close().await.unwrap();
    let shared = JobShared::default();
    let mut attempts = 0;
    let (ready_tx, ready_rx) = futures::channel::oneshot::channel();
    let mut ready_tx = Some(ready_tx);
    let transfer = download_part(&dir, &shared, async |_file| {
        attempts += 1;
        ready_tx.take().unwrap().send(()).unwrap();
        let mut body = futures::stream::pending::<std::io::Result<Vec<u8>>>();
        next_body_chunk(&mut body, &shared, Duration::from_secs(60)).await?;
        Ok(())
    });
    let cancel = async {
        ready_rx.await.unwrap();
        shared.cancel();
    };
    let (outcome, ()) = compio::time::timeout(Duration::from_secs(2), async {
        futures::join!(transfer, cancel)
    })
    .await
    .unwrap();
    assert!(matches!(outcome, Err(TaskError::Cancelled)));
    assert_eq!(attempts, 1);
    assert!(foreign.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    remove_part(foreign).await;
    std::fs::remove_dir(dir).unwrap();
}

#[compio::test]
async fn dropping_a_pending_transfer_removes_only_its_exclusive_part() {
    let dir = tempfile::tempdir().unwrap();
    let foreign = dir.path().join("other.part");
    std::fs::write(&foreign, b"other").unwrap();
    for after_write in [false, true] {
        let shared = JobShared::default();
        let (ready, waiting) = oneshot::channel();
        let mut ready = Some(ready);
        let transfer = download_part(dir.path(), &shared, async |file| {
            if after_write {
                Cursor::new(file)
                    .write_all(b"partial".to_vec())
                    .await
                    .0
                    .unwrap();
            }
            ready.take().unwrap().send(()).unwrap();
            std::future::pending().await
        });
        let futures::future::Either::Right((Ok(()), pending)) =
            futures::future::select(Box::pin(transfer), waiting).await
        else {
            panic!("transfer ended before the controlled pause");
        };
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        drop(pending);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read(&foreign).unwrap(), b"other");
    }
}

fn enqueue_song(manager: &mut DownloadManager, dir: &Path, id: &str) -> Arc<JobShared> {
    let request = DownloadRequest {
        song_id: id.into(),
        level: AudioQuality::Exhigh,
        title: id.into(),
        artist: String::new(),
        album: String::new(),
        target: DownloadTarget {
            dir: dir.to_owned(),
            base: id.into(),
        },
    };
    manager.remember_disk(Arc::from(dir.join(id).display().to_string()), false);
    let api = manager.api.clone();
    manager.enqueue(&api, request).unwrap();
    Arc::clone(&manager.jobs[id].shared)
}

fn cancelled_titles(events: impl Iterator<Item = DownloadEvent>) -> Vec<String> {
    let mut titles: Vec<_> = events
        .map(|event| match event {
            DownloadEvent::Cancelled { title } => title,
            other => panic!("unexpected shutdown result: {other:?}"),
        })
        .collect();
    titles.sort();
    titles
}

#[compio::test]
async fn shutdown_delivers_unpolled_tag_and_late_publication_failures_once() {
    let dir = tempfile::tempdir().unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api.clone());
    let (ready, waiting) = oneshot::channel();
    let (release, gate) = oneshot::channel();
    let mut controls = Some((ready, gate));
    let run = async move |_: &mut ApiState, request: DownloadRequest, _: &Arc<JobShared>| {
        match request.song_id.as_str() {
            "tags" => Ok(DownloadOutcome {
                path: request.target.file_path("mp3"),
                level: "exhigh".into(),
                file_type: "mp3".into(),
                tag_error: Some("bad tag".into()),
            }),
            "transfer" => Err(TaskError::Retryable("stalled".into())),
            _ => {
                // 写入者越过最后一次取消检查，排空开始后才返回发布失败。
                let (ready, gate) = controls.take().unwrap();
                ready.send(()).unwrap();
                gate.await.unwrap();
                Err(TaskError::Failed("destination exists".into()))
            }
        }
    };
    manager.worker = Some(DownloadWorker::start(api, run));
    for id in ["tags", "transfer", "publish"] {
        enqueue_song(&mut manager, dir.path(), id);
    }
    compio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(manager.shutdown().now_or_never().is_none());
    release.send(()).unwrap();
    let events: Vec<_> = compio::time::timeout(Duration::from_secs(5), manager.shutdown())
        .await
        .unwrap()
        .collect();
    assert_eq!(events.len(), 3);
    assert!(events.iter().any(|event| matches!(event,
        DownloadEvent::Finished { title, tag_error: Some(error), .. }
            if title == "tags" && error == "bad tag"
    )));
    for (id, message) in [("transfer", "stalled"), ("publish", "destination exists")] {
        assert!(events.iter().any(|event| matches!(event,
            DownloadEvent::Failed { title, error } if title == id && error == message
        )));
    }
    assert!(manager.shutdown().await.next().is_none());
}

#[compio::test]
async fn shutdown_does_not_repeat_failure_already_taken_by_poll() {
    let dir = tempfile::tempdir().unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api.clone());
    manager.worker = Some(DownloadWorker::start(api, async |_, _, _| {
        Err(TaskError::Failed("denied".into()))
    }));
    enqueue_song(&mut manager, dir.path(), "reported");
    compio::time::timeout(Duration::from_secs(5), manager.worker.take().unwrap().done)
        .await
        .unwrap()
        .unwrap();
    assert!(manager.poll().iter().any(|event| matches!(event,
        DownloadEvent::Failed { title, error } if title == "reported" && error == "denied"
    )));
    assert!(manager.shutdown().await.next().is_none());
}
#[compio::test]
async fn shutdown_wakes_pending_body_and_does_not_start_queued_download() {
    let dir = tempfile::tempdir().unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api.clone());
    let (ready, waiting) = oneshot::channel();
    let mut ready = Some(ready);
    manager.worker = Some(DownloadWorker::start(
        api,
        async move |_, request, shared| {
            download_part(&request.target.dir, shared, async |file| {
                Cursor::new(file)
                    .write_all(b"partial".to_vec())
                    .await
                    .0
                    .unwrap();
                ready.take().unwrap().send(()).unwrap();
                let mut body = futures::stream::pending::<std::io::Result<Vec<u8>>>();
                next_body_chunk(&mut body, shared, Duration::from_secs(60)).await?;
                Ok(())
            })
            .await?;
            panic!("pending body completed");
        },
    ));
    enqueue_song(&mut manager, dir.path(), "one");
    let queued = enqueue_song(&mut manager, dir.path(), "two");
    waiting.await.unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    let events = compio::time::timeout(Duration::from_secs(5), manager.shutdown())
        .await
        .unwrap();
    assert!(!queued.started.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(cancelled_titles(events), ["one", "two"]);
    assert!(!manager.is_busy("one") && !manager.is_busy("two"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[compio::test]
async fn shutdown_still_waits_for_cancelled_writer_after_interrupted_wait() {
    let dir = tempfile::tempdir().unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api.clone());
    let (ready, waiting) = oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let mut controls = Some((ready, gate));
    manager.worker = Some(DownloadWorker::start(
        api,
        async move |_, request, shared| {
            let (ready, gate) = controls.take().unwrap();
            let (part, file) = create_part(&request.target.dir).await?;
            file.close().await.unwrap();
            publish_part(
                part,
                request.target.file_path("mp3"),
                Arc::clone(shared),
                move |path| {
                    let mut writer = std::fs::OpenOptions::new().write(true).open(path)?;
                    ready.send(path.to_owned()).unwrap();
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                    std::io::Write::write_all(&mut writer, b"tag")?;
                    Ok(())
                },
            )
            .await?;
            panic!("cancelled writer published a file");
        },
    ));
    enqueue_song(&mut manager, dir.path(), "song");
    let part = waiting.await.unwrap();
    assert!(manager.cancel("song"));
    assert!(!manager.is_active());
    assert!(manager.shutdown().now_or_never().is_none());
    assert!(manager.shutdown().now_or_never().is_none());
    assert!(part.exists());
    release.send(()).unwrap();
    let events = compio::time::timeout(Duration::from_secs(5), manager.shutdown())
        .await
        .unwrap();
    assert_eq!(cancelled_titles(events), ["song"]);
    assert!(!part.exists());
    assert!(!dir.path().join("song.mp3").exists());
}

#[compio::test]
async fn shutdown_drains_the_new_worker_after_an_idle_exit() {
    let dir = tempfile::tempdir().unwrap();
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api);
    let first = enqueue_song(&mut manager, dir.path(), "first");
    assert!(manager.cancel("first"));
    let worker = manager.worker.as_mut().unwrap();
    (&mut worker.done).await.unwrap();
    assert!(matches!(
        *first.outcome.lock(),
        Some(Err(TaskError::Cancelled))
    ));
    let next = enqueue_song(&mut manager, dir.path(), "next");
    assert_eq!(
        cancelled_titles(manager.shutdown().await),
        ["first", "next"]
    );
    assert!(!next.started.load(std::sync::atomic::Ordering::SeqCst));
}

#[compio::test]
async fn empty_chunks_are_not_progress_and_real_chunks_are_returned_in_order() {
    let shared = JobShared::default();
    let mut stream = futures::stream::iter([
        Ok::<_, std::io::Error>(vec![]),
        Ok(vec![1]),
        Ok(vec![]),
        Ok(vec![2]),
    ])
    .chain(futures::stream::pending());
    assert_eq!(
        next_body_chunk(&mut stream, &shared, Duration::from_secs(1))
            .await
            .unwrap(),
        Some(vec![1])
    );
    assert_eq!(
        next_body_chunk(&mut stream, &shared, Duration::from_secs(1))
            .await
            .unwrap(),
        Some(vec![2])
    );
    assert!(matches!(
        next_body_chunk(&mut stream, &shared, Duration::from_millis(2)).await,
        Err(TaskError::Retryable(_))
    ));
}

#[compio::test]
async fn disk_cache_evicts_incrementally_and_preserves_authoritative_completion() {
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api);
    for i in 0..=4096 {
        manager.remember_disk(Arc::from(i.to_string()), false);
    }
    assert_eq!(manager.disk_cache.len(), 4096);
    assert!(!manager.disk_cache.contains_key("0"));
    assert_eq!(manager.disk_cache.get("1"), Some(&false));
    manager.remember_disk(Arc::from("4096"), true);
    manager.remember_disk(Arc::from("4096"), false);
    assert_eq!(manager.disk_cache.get("4096"), Some(&true));
    assert_eq!(manager.disk_order.len(), manager.disk_cache.len());
    manager.clear_disk_cache();
    assert!(manager.disk_order.is_empty());
    assert!(manager.disk_cache.is_empty());
}

#[compio::test]
async fn current_target_is_reused_until_download_metadata_changes() {
    let api = ApiState::new(None, cyper::Client::builder().build().unwrap()).unwrap();
    let mut manager = DownloadManager::new(api);
    let root = std::env::temp_dir();
    let key = root.join("first - artist").display().to_string();
    manager.remember_disk(Arc::from(key), true);
    assert_eq!(
        manager.current_state(&root, "1", "first", "artist", ""),
        DownloadState::Done
    );
    assert_eq!(
        manager.current_state(&root, "1", "first", "artist", ""),
        DownloadState::Done
    );
    assert!(manager.disk_pending.is_empty());
    assert_eq!(
        manager.current_state(&root, "1", "corrected", "artist", ""),
        DownloadState::NotDownloaded
    );
    assert_eq!(manager.disk_pending.len(), 1);
    assert_eq!(
        manager.disk_pending.values().next().unwrap().base,
        "corrected - artist"
    );
}
