use super::PlaybackQueue;
use super::PlaybackRepeatMode;
use super::PlaybackRuntimeState;
use super::PlaybackTrack;
use crate::app::home::HOME_PRIVATE_ROAM_TILE_ID;
use crate::app::playlist::PlaylistPageFetch;
use crate::app::playlist::PlaylistState;
use crate::app::playlist_pagination::PlaylistPagination;
use crate::app::playlist_pagination::apply_page;
use crate::app::roam::bound_private_roam_queue;
use crate::data::playback_session::PlaylistCursor;
use crate::tmplayer::FullscreenPlaylistItemSeed;
use crate::tmplayer::HostPlaybackState;
use crate::tmplayer::HostRepeatMode;
use std::sync::Arc;
use std::time::Duration;

fn song(id: &str) -> PlaybackTrack {
    PlaybackTrack {
        song_id: id.to_owned(),
        title: id.to_owned(),
        artist: "artist".into(),
        album: "album".into(),
        duration_ms: 1250,
        cover_url: None,
        cover: None,
        lyrics: None,
    }
}

#[test]
fn same_length_queue_replacement_invalidates_identical_ids_and_durations() {
    let mut queue = PlaybackQueue::default();
    queue.replace(vec![song("a"), song("b")]);
    let original = queue.revision();
    let mut updated = song("a");
    updated.title = "new title".into();
    updated.artist = "new artist".into();
    updated.album = "new album".into();
    queue.replace(vec![updated, song("b")]);
    assert_ne!(queue.revision(), original);
    let seed = FullscreenPlaylistItemSeed::from(&queue[0]);
    assert_eq!(seed.title, "new title");
    assert_eq!(seed.artist, "new artist");
    assert_eq!(seed.album, "new album");
    assert_eq!(seed.duration, Duration::from_millis(1250));
    let renamed = queue.revision();
    queue.replace(vec![song("b"), song("a")]);
    assert_ne!(queue.revision(), renamed);
    assert_eq!(queue[0].song_id, "b");
    let reordered = queue.revision();
    queue.replace(Vec::new());
    assert!(queue.is_empty());
    assert_ne!(queue.revision(), reordered);
}

#[test]
fn same_size_cover_replacement_and_removal_invalidate_once() {
    let mut queue = PlaybackQueue::default();
    let first: Arc<[u8]> = Arc::from([1, 2, 3]);
    queue.set_cover(Some(first.clone()));
    let before = queue.revision();
    queue.set_cover(Some(first));
    assert_eq!(queue.revision(), before);
    queue.set_cover(Some(Arc::from([3, 2, 1])));
    assert_ne!(queue.revision(), before);
    assert_eq!(queue.cover().unwrap().as_ref(), &[3, 2, 1]);
    let replaced = queue.revision();
    queue.set_cover(None);
    assert_ne!(queue.revision(), replaced);
    let cleared = queue.revision();
    queue.set_cover(None);
    assert_eq!(queue.revision(), cleared);
}

#[test]
fn bounded_roam_append_refreshes_a_full_window_without_length_change() {
    let mut queue = PlaybackQueue::default();
    queue.replace((0..256).map(|id| song(&id.to_string())).collect());
    let before = queue.revision();
    let mut current = Some(255);
    let mut advance = false;
    let tracks = queue.edit();
    tracks.push(song("256"));
    bound_private_roam_queue(
        tracks,
        &mut current,
        Some(HOME_PRIVATE_ROAM_TILE_ID),
        &mut advance,
    );
    assert_eq!(queue.len(), 256);
    assert_ne!(queue.revision(), before);
    assert_eq!(queue[current.unwrap()].song_id, "255");
    assert_eq!(queue.last().unwrap().song_id, "256");
}

fn pager() -> PlaylistPagination {
    PlaylistPagination::new(PlaylistCursor {
        source_id: "playlist".into(),
        next_offset: 1,
        total_tracks: Some(2),
        has_more: true,
    })
}

fn next_page() -> PlaylistPageFetch {
    PlaylistPageFetch {
        source_id: "playlist".into(),
        offset: 1,
        tracks: vec![song("second").as_playlist_track()],
        next_offset: 2,
        has_more: false,
    }
}

#[test]
fn page_updates_only_the_matching_playback_owner() {
    let mut queue = PlaybackQueue::default();
    queue.replace(vec![song("first")]);
    let owner = pager();
    let other = pager();
    let mut browse = PlaylistState::default();
    let original = queue.revision();
    assert!(!apply_page(
        &other,
        next_page(),
        &mut browse,
        Some(&owner),
        &mut queue,
    ));
    assert_eq!(queue.revision(), original);
    assert_eq!(queue.len(), 1);
    assert!(apply_page(
        &owner,
        next_page(),
        &mut browse,
        Some(&owner),
        &mut queue,
    ));
    assert_ne!(queue.revision(), original);
    assert_eq!(queue[1].song_id, "second");
    let appended = queue.revision();
    let mut empty = next_page();
    empty.tracks.clear();
    assert!(apply_page(
        &owner,
        empty,
        &mut browse,
        Some(&owner),
        &mut queue,
    ));
    assert_eq!(queue.revision(), appended);
}

#[test]
fn fullscreen_conversions_preserve_runtime_and_repeat_modes() {
    for (state, expected) in [
        (PlaybackRuntimeState::Playing, HostPlaybackState::Playing),
        (PlaybackRuntimeState::Paused, HostPlaybackState::Paused),
        (PlaybackRuntimeState::Stopped, HostPlaybackState::Stopped),
    ] {
        assert_eq!(HostPlaybackState::from(state), expected);
    }
    for (mode, expected) in [
        (PlaybackRepeatMode::Sequence, HostRepeatMode::Sequence),
        (PlaybackRepeatMode::Shuffle, HostRepeatMode::Shuffle),
        (PlaybackRepeatMode::LoopAll, HostRepeatMode::LoopAll),
        (PlaybackRepeatMode::LoopOne, HostRepeatMode::LoopOne),
    ] {
        assert_eq!(HostRepeatMode::from(mode), expected);
    }
}
