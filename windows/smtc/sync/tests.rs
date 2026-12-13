use super::SyncState;
use crate::app::mpris_bridge::MetadataUpdate::{Clear, Set, Unchanged};
use crate::app::mpris_bridge::{MetadataUpdate, MprisSyncPayload};
use crate::app::playback_controller::PlaybackRuntimeState::{Paused, Playing, Stopped};
use crate::app::playback_controller::{PlaybackRuntimeState, PlaybackTrack};
use std::sync::Arc;
use std::time::Duration;

fn song(title: &str) -> PlaybackTrack {
    PlaybackTrack {
        song_id: title.into(),
        title: title.into(),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: 120_000,
        cover_url: None,
        cover: None,
        lyrics: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Status,
    Display,
    Timeline,
}

#[derive(Default)]
struct Recorder {
    state: SyncState,
    statuses: Vec<Option<PlaybackRuntimeState>>,
    displays: Vec<Option<String>>,
    timelines: Vec<(u64, i64)>,
}

impl Recorder {
    fn send(
        &mut self,
        metadata: MetadataUpdate,
        playback: PlaybackRuntimeState,
        seconds: u64,
        fail: Option<Stage>,
    ) {
        let check = |stage| {
            if fail == Some(stage) {
                return Err(stage);
            }
            Ok(())
        };
        let result = self.state.apply(
            MprisSyncPayload {
                identity: Arc::new("CNMPlayer".into()),
                playback,
                position: Duration::from_secs(seconds),
                metadata,
            },
            |status| {
                self.statuses.push(status);
                check(Stage::Status)
            },
            |track| {
                self.displays.push(track.map(|track| track.title.clone()));
                check(Stage::Display)
            },
            |position, duration| {
                self.timelines.push((position.as_secs(), duration));
                check(Stage::Timeline)
            },
        );
        assert_eq!(result.err(), fail);
    }
}

#[test]
fn first_set_status_failure_survives_until_heartbeat_commits_it() {
    let mut sink = Recorder::default();
    sink.send(Unchanged, Stopped, 0, None);
    sink.send(Set(song("A")), Playing, 1, Some(Stage::Status));
    assert!(sink.displays.is_empty());
    assert!(sink.timelines.is_empty());

    // 没有新封面或歌词触发第二次 Set，使用最新的暂停状态和进度重试。
    sink.send(Unchanged, Paused, 4, None);
    sink.send(Unchanged, Paused, 5, None);
    assert_eq!(sink.statuses, [Some(Playing), Some(Paused)]);
    assert_eq!(sink.displays, [Some("A".to_owned())]);
    assert_eq!(sink.timelines, [(4, 1_200_000_000), (5, 1_200_000_000)]);
}

#[test]
fn retry_resumes_at_failed_stage_and_releases_committed_cover() {
    let mut sink = Recorder::default();
    let mut track = song("A");
    let cover: Arc<[u8]> = Arc::from([7_u8, 8, 9]);
    let weak = Arc::downgrade(&cover);
    track.cover = Some(cover);
    sink.send(Set(track), Playing, 1, Some(Stage::Display));
    assert_eq!(weak.strong_count(), 1);
    assert!(sink.timelines.is_empty());
    sink.send(Unchanged, Playing, 2, Some(Stage::Timeline));
    assert!(weak.upgrade().is_none());
    sink.send(Unchanged, Playing, 3, None);
    assert_eq!(sink.statuses, [Some(Playing)]);
    assert_eq!(sink.displays, [Some("A".to_owned()), Some("A".to_owned())]);
    assert_eq!(sink.timelines, [(2, 1_200_000_000), (3, 1_200_000_000)]);
}

#[test]
fn clear_discards_uncommitted_set_and_heartbeats_do_not_revive_it() {
    let mut sink = Recorder::default();
    sink.send(Set(song("A")), Playing, 1, Some(Stage::Status));
    sink.send(Clear, Stopped, 0, None);
    sink.send(Unchanged, Stopped, 0, None);
    assert_eq!(sink.statuses, [Some(Playing)]);
    assert_eq!(sink.displays, [None]);
    assert_eq!(sink.timelines, [(0, 0)]);
}

#[test]
fn failed_clear_retries_until_timeline_is_reset_then_stays_closed() {
    let mut sink = Recorder::default();
    sink.send(Set(song("A")), Playing, 1, None);
    sink.send(Clear, Stopped, 0, Some(Stage::Status));
    sink.send(Unchanged, Stopped, 0, Some(Stage::Display));
    sink.send(Unchanged, Stopped, 0, Some(Stage::Timeline));
    sink.send(Unchanged, Stopped, 0, None);
    sink.send(Unchanged, Stopped, 0, None);
    assert_eq!(sink.statuses, [Some(Playing), None, None]);
    assert_eq!(sink.displays, [Some("A".to_owned()), None, None]);
    assert_eq!(sink.timelines, [(1, 1_200_000_000), (0, 0), (0, 0)]);
}

#[test]
fn latest_set_supersedes_both_failed_clear_and_older_set() {
    let mut sink = Recorder::default();
    sink.send(Set(song("A")), Playing, 1, None);
    sink.send(Clear, Stopped, 0, Some(Stage::Display));
    sink.send(Set(song("B")), Playing, 2, Some(Stage::Status));
    sink.send(Set(song("C")), Playing, 3, None);
    sink.send(Unchanged, Playing, 4, None);
    assert_eq!(
        sink.displays,
        [Some("A".to_owned()), None, Some("C".to_owned())]
    );
    assert_eq!(
        sink.timelines,
        [(1, 1_200_000_000), (3, 1_200_000_000), (4, 1_200_000_000)]
    );
}
