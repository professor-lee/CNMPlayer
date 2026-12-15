use super::super::owned_task::spawn_shared;
use super::super::playback_controller::PlaybackTrack;
use super::super::playlist::PlaylistPageFetch;
use super::super::playlist::PlaylistPageTask;
use super::super::playlist::PlaylistState;
use super::super::playlist_pagination::PlaylistPagination;
use super::super::playlist_pagination::apply_page;
use super::super::tracks::PlaylistTrack;
use super::super::tracks::PlaylistTrackKind;
use super::page_snapshot;
use crate::data::playback_session::PlaylistCursor;
use crate::render::wake::WakeSignal;
use cria::ApiResponse;
use cria::PlaylistSnapshot;
use serde_json::json;

fn track(id: &str) -> PlaylistTrack {
    PlaylistTrack {
        kind: PlaylistTrackKind::Song,
        id: Some(id.to_string()),
        title: id.to_string(),
        artist: "artist".to_string(),
        album: "album".to_string(),
        cover_url: None,
        duration_ms: 1000,
        duration: "00:01".to_string(),
    }
}

fn pagination(id: &str) -> PlaylistPagination {
    PlaylistPagination::restore(PlaylistCursor {
        source_id: id.to_string(),
        next_offset: 100,
        total_tracks: Some(101),
        has_more: true,
    })
}

fn detail(count: usize) -> ApiResponse {
    let ids: Vec<_> = (1..=count).map(|id| json!({"id": id})).collect();
    ApiResponse {
        status: 200,
        body: json!({"code": "200", "playlist": {"trackIds": ids}}),
        cookie: Vec::new(),
    }
}

#[compio::test]
async fn restored_owner_loads_once_across_browse_playback_and_cancellation() {
    let restored = pagination("p");
    let playback = restored.clone();
    let slot = restored.0.borrow().snapshot.clone();
    let truncated = ApiResponse {
        status: 200,
        body: json!({"code": 200, "playlist": {"tracks": [{"id": 1, "name": "A"}]}}),
        cookie: Vec::new(),
    };
    assert!(page_snapshot(&slot, async { Ok(truncated) }).await.is_err());
    let snapshot = page_snapshot(&slot, async { Ok(detail(101)) })
        .await
        .unwrap();
    restored.cancel();
    let playback_slot = playback.0.borrow().snapshot.clone();
    let next = page_snapshot(&playback_slot, async { panic!("reloaded detail") })
        .await
        .unwrap();
    assert!(std::ptr::eq(snapshot, next));
    assert_eq!(next.len(), 101);
    assert_eq!(
        serde_json::to_value(playback.cursor()).unwrap(),
        json!({"source_id": "p", "next_offset": 100, "total_tracks": 101, "has_more": true})
    );
}

#[compio::test]
async fn reopening_seeds_only_the_matching_empty_slot_and_keeps_the_playing_order() {
    let playing = pagination("p");
    let open = |id: &str, count| {
        PlaylistPagination::opened(
            id.into(),
            100,
            PlaylistSnapshot::from_detail(&detail(count)).unwrap(),
        )
    };
    assert!(playing.reopen(&open("other", 110)).is_none());
    let original = open("p", 120);
    let browse = playing.reopen(&original).unwrap();
    assert!(playing.same_source(&browse));
    let newer = open("p", 140);
    let reopened = playing.reopen(&newer).unwrap();
    assert_eq!(reopened.cursor().total_tracks, Some(120));
    assert!(!playing.same_source(&newer));
    let slot = playing.0.borrow().snapshot.clone();
    let snapshot = page_snapshot(&slot, async { panic!("reloaded detail") })
        .await
        .unwrap();
    assert_eq!(snapshot.len(), 120);
    assert_eq!(newer.cursor().total_tracks, Some(140));
    assert_eq!(playing.cursor().next_offset, 100);

    let shorter = pagination("p").reopen(&open("p", 100)).unwrap();
    assert_eq!(shorter.cursor().total_tracks, Some(100));
    assert!(!shorter.has_more());
}

async fn complete(pagination: &PlaylistPagination, id: &str, offset: usize) {
    let page = PlaylistPageFetch {
        source_id: id.to_string(),
        offset,
        tracks: vec![track("101")],
        next_offset: 101,
        has_more: false,
    };
    let future: PlaylistPageTask = Box::pin(async move { Some(Ok(page)) });
    let wake = WakeSignal::default();
    pagination.0.borrow_mut().pending = Some(spawn_shared(future, wake.clone()));
    wake.wait().await;
}

#[compio::test]
async fn browsing_and_playback_share_page_and_preserve_focus() {
    let pagination = pagination("playlist-a");
    let playback = pagination.clone();
    let mut browse = PlaylistState {
        id: Some("playlist-a".to_string()),
        ..Default::default()
    };
    browse.set_tracks(vec![track("99"), track("100")]);
    browse.set_focus(1);
    browse.pagination = Some(pagination.clone());
    let mut queue: Vec<_> = browse
        .tracks
        .iter()
        .filter_map(PlaybackTrack::from_playlist_track)
        .collect();
    complete(&pagination, "playlist-a", 100).await;
    let page = playback.take_ready().unwrap().unwrap();
    assert!(apply_page(
        &playback,
        page,
        &mut browse,
        Some(&playback),
        &mut queue
    ));
    assert_eq!(
        queue
            .iter()
            .map(|track| track.song_id.as_str())
            .collect::<Vec<_>>(),
        ["99", "100", "101"]
    );
    assert_eq!(
        browse
            .tracks
            .iter()
            .map(|track| track.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["99", "100", "101"]
    );
    assert_eq!(browse.focused_idx, 1);
    assert_eq!(browse.total_tracks, Some(101));
    assert_eq!(pagination.cursor().next_offset, 101);
    assert!(!pagination.has_more());
    assert!(
        pagination.take_ready().is_none(),
        "同一个共享回包不能追加两次"
    );
}

#[compio::test]
async fn switching_to_daily_drops_old_cursor_but_playback_remains_bound() {
    let playing = pagination("playlist-a");
    let mut browse = PlaylistState::default();
    browse.set_tracks(vec![track("100")]);
    browse.pagination = Some(playing.clone());
    browse.total_tracks = Some(101);
    let mut queue: Vec<_> = browse
        .tracks
        .iter()
        .filter_map(PlaybackTrack::from_playlist_track)
        .collect();
    complete(&playing, "playlist-a", 100).await;
    browse.id = Some("daily".to_string());
    browse.set_tracks(vec![track("daily-song")]);
    assert!(browse.pagination.is_none());
    assert_eq!(browse.total_tracks, None);
    assert!(!playing.is_pending());
    assert!(
        playing.take_ready().is_none(),
        "切换来源取消旧页，已就绪结果也不能落地"
    );
    complete(&playing, "playlist-a", 100).await;
    let page = playing.take_ready().unwrap().unwrap();
    apply_page(&playing, page, &mut browse, Some(&playing), &mut queue);
    assert_eq!(browse.tracks[0].id.as_deref(), Some("daily-song"));
    assert_eq!(
        queue
            .iter()
            .map(|track| track.song_id.as_str())
            .collect::<Vec<_>>(),
        ["100", "101"]
    );
}

#[compio::test]
async fn wrong_source_or_offset_cannot_advance_cursor() {
    let pagination = pagination("playlist-a");
    for (source, offset) in [("playlist-b", 100), ("playlist-a", 0)] {
        complete(&pagination, source, offset).await;
        assert!(pagination.take_ready().is_none());
        assert_eq!(pagination.cursor().next_offset, 100);
        assert!(pagination.has_more());
    }
}
