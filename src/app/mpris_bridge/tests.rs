use super::{ControlSender, MetadataUpdate, MprisControlEvent, MprisSyncPayload, PendingSnapshot};
use crate::app::playback_controller::{PlaybackRuntimeState, PlaybackTrack};
use crate::render::wake::WakeSignal;
use std::sync::Arc;
use std::time::Duration;

// WinRT 适配层只在 Windows 编译；提交与重试顺序可在所有平台验证。
#[cfg(not(windows))]
#[path = "../../../windows/smtc/sync.rs"]
mod smtc_sync;

fn song(id: &str) -> MetadataUpdate {
    MetadataUpdate::Set(PlaybackTrack {
        song_id: id.into(),
        title: format!("Song {id}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: 120_000,
        cover_url: None,
        cover: Some(Arc::from([1_u8, 2, 3])),
        lyrics: None,
    })
}

fn snapshot(metadata: MetadataUpdate, position: u64) -> MprisSyncPayload {
    MprisSyncPayload {
        identity: Arc::new(format!("Player {position}")),
        playback: if position == 0 {
            PlaybackRuntimeState::Stopped
        } else {
            PlaybackRuntimeState::Playing
        },
        position: Duration::from_secs(position),
        metadata,
    }
}

#[test]
fn progress_coalesces_without_dropping_or_replaying_pending_metadata() {
    let pending = PendingSnapshot::default();
    let receiver = pending.clone();
    assert!(pending.push(snapshot(song("A"), 1)));
    assert!(!pending.push(snapshot(MetadataUpdate::Unchanged, 2)));
    let mut pause = snapshot(MetadataUpdate::Unchanged, 3);
    pause.playback = PlaybackRuntimeState::Paused;
    assert!(!pending.push(pause));
    let latest = receiver.take().unwrap();
    assert_eq!(latest.identity.as_str(), "Player 3");
    assert_eq!(latest.playback, PlaybackRuntimeState::Paused);
    assert_eq!(latest.position, Duration::from_secs(3));
    assert!(matches!(
        latest.metadata,
        MetadataUpdate::Set(ref track) if track.song_id == "A"
    ));
    assert!(pending.push(snapshot(MetadataUpdate::Unchanged, 4)));
    assert!(matches!(
        receiver.take().unwrap().metadata,
        MetadataUpdate::Unchanged
    ));
}

#[test]
fn clear_releases_pending_cover_and_survives_later_status_updates() {
    let pending = PendingSnapshot::default();
    let initial = song("A");
    let MetadataUpdate::Set(track) = &initial else {
        unreachable!();
    };
    let cover = Arc::downgrade(track.cover.as_ref().unwrap());
    assert!(pending.push(snapshot(initial, 1)));
    assert!(!pending.push(snapshot(MetadataUpdate::Clear, 0)));
    assert!(cover.upgrade().is_none());
    assert!(!pending.push(snapshot(MetadataUpdate::Unchanged, 0)));
    let latest = pending.take().unwrap();
    assert!(matches!(latest.metadata, MetadataUpdate::Clear));
    assert_eq!(latest.position, Duration::ZERO);
    assert_eq!(latest.playback, PlaybackRuntimeState::Stopped);
    assert!(pending.push(snapshot(MetadataUpdate::Unchanged, 0)));
    assert!(matches!(
        pending.take().unwrap().metadata,
        MetadataUpdate::Unchanged
    ));
}

#[test]
fn newest_explicit_update_wins_even_across_logout_and_an_active_export() {
    let pending = PendingSnapshot::default();
    assert!(pending.push(snapshot(song("A"), 1)));
    let exporting = pending.take().unwrap();
    assert!(pending.push(snapshot(MetadataUpdate::Clear, 0)));
    assert!(!pending.push(snapshot(song("B"), 1)));
    assert!(!pending.push(snapshot(song("C"), 2)));
    assert!(!pending.push(snapshot(MetadataUpdate::Unchanged, 3)));
    assert!(matches!(
        exporting.metadata,
        MetadataUpdate::Set(ref track) if track.song_id == "A"
    ));
    assert!(matches!(
        pending.take().unwrap().metadata,
        MetadataUpdate::Set(ref track) if track.song_id == "C"
    ));
}

#[test]
fn remote_commands_wake_the_ui_after_enqueue_and_preserve_order() {
    let wake = WakeSignal::default();
    let (tx, rx) = ControlSender::channel(wake.clone());
    tx.clone().send(MprisControlEvent::Play).unwrap();
    assert!(wake.take());
    assert!(matches!(rx.try_recv(), Ok(MprisControlEvent::Play)));
    tx.send(MprisControlEvent::Pause).unwrap();
    tx.send(MprisControlEvent::SeekAbsoluteMicros(123_456))
        .unwrap();
    assert!(wake.take());
    assert!(matches!(rx.try_recv(), Ok(MprisControlEvent::Pause)));
    assert!(matches!(
        rx.try_recv(),
        Ok(MprisControlEvent::SeekAbsoluteMicros(123_456))
    ));
    drop(rx);
    assert!(tx.send(MprisControlEvent::Stop).is_err());
    assert!(!wake.take());
}
