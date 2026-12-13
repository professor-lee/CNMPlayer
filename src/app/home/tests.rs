use super::HomeState;
use super::HomeTile;
use crate::app::browse_controller::BrowseController;
use crate::render::wake::WakeSignal;
use compio::time::timeout;
use futures::channel::oneshot;
use std::time::Duration;

fn tiles(id: &str) -> Vec<HomeTile> {
    vec![tile(id)]
}

fn tile(id: &str) -> HomeTile {
    HomeTile::from_recommendation(Some(id.to_owned()), id.to_owned(), String::new(), None)
}

fn focused_id(home: &HomeState) -> Option<&str> {
    home.focused_tile()?.id.as_deref()
}

#[test]
fn recommendations_keep_the_roam_song_cover_loaded_before_them() {
    let mut home = HomeState::default();
    home.focus_prev();
    home.tiles[home.focused_idx].cover.url = Some("current-song".into());
    home.set_tiles(super::prioritize_home_tiles(tiles("extra"), true));
    assert_eq!(
        home.focused_tile().unwrap().cover.url.as_deref(),
        Some("current-song")
    );
}

#[test]
fn offline_home_reaches_roam_and_keeps_radar_selected_when_its_id_arrives() {
    let mut home = HomeState::default();
    assert_eq!(focused_id(&home), Some(super::HOME_DAILY_RECOMMEND_TILE_ID));
    home.focus_prev();
    assert_eq!(focused_id(&home), Some(super::HOME_PRIVATE_ROAM_TILE_ID));
    home.focus_prev();
    assert_eq!(home.focused_tile().unwrap().title, "私人雷达");

    let mut radar = tile("radar-playlist");
    radar.title = "私人雷达".to_owned();
    home.set_tiles(super::prioritize_home_tiles(vec![radar], false));
    assert_eq!(focused_id(&home), Some("radar-playlist"));
}

#[compio::test]
async fn late_refresh_and_local_collapse_keep_roam_selected() {
    let wake = WakeSignal::default();
    let mut home = HomeState::default();
    home.set_columns(3);
    home.set_visible_rows(1);
    let refresh = || async { super::prioritize_home_tiles(tiles("extra"), true) };
    home.start_refresh(refresh(), wake.clone());
    home.focus_next();
    home.focus_next();
    timeout(Duration::from_secs(1), wake.wait()).await.unwrap();
    let result = home.take_refresh().unwrap().unwrap();
    home.set_tiles(result);
    assert_eq!(focused_id(&home), Some(super::HOME_PRIVATE_ROAM_TILE_ID));
    assert_eq!(home.effective_scroll_row_offset(), 0);

    home.start_refresh(refresh(), wake.clone());
    timeout(Duration::from_secs(1), wake.wait()).await.unwrap();
    home.hide_more_recommendations();
    assert!(home.take_refresh().is_none());
    assert_eq!(focused_id(&home), Some(super::HOME_PRIVATE_ROAM_TILE_ID));
    assert_eq!(home.effective_scroll_row_offset(), 0);
    home.focus_next();
    assert_eq!(home.focused_idx, 0);
}

#[test]
fn refresh_follows_a_moved_playlist_id_then_falls_back_when_removed() {
    let mut home = HomeState::default();
    home.set_columns(4);
    home.tiles.extend(["a", "b", "c", "d", "e"].map(tile));
    home.focus_prev();
    assert_eq!(home.effective_scroll_row_offset(), 2);

    let mut moved = tile("e");
    moved.title = "renamed".to_owned();
    home.set_tiles(super::prioritize_home_tiles(vec![moved, tile("a")], true));
    assert_eq!(focused_id(&home), Some("e"));
    assert_eq!(home.effective_scroll_row_offset(), 1);

    home.set_tiles(super::prioritize_home_tiles(tiles("a"), true));
    assert_eq!(home.focused_idx, 0);
    assert_eq!(home.effective_scroll_row_offset(), 0);
}

#[compio::test]
async fn hiding_more_recommendations_cancels_pending_refresh_and_resets_removed_focus() {
    let wake = WakeSignal::default();
    let mut home = HomeState::default();
    let (started_tx, started_rx) = oneshot::channel();
    let (mut release_tx, release_rx) = oneshot::channel::<()>();
    home.start_refresh(
        async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            tiles("late-extra")
        },
        wake,
    );
    started_rx.await.unwrap();
    home.tiles.push(tile("extra"));
    home.focus_prev();
    assert_eq!(focused_id(&home), Some("extra"));

    home.hide_more_recommendations();
    assert_eq!(home.tiles.len(), 3);
    assert_eq!(home.focused_idx, 0);
    assert_eq!(home.effective_scroll_row_offset(), 0);
    timeout(Duration::from_secs(1), release_tx.cancellation())
        .await
        .unwrap();
    assert!(home.take_refresh().is_none());
}

#[compio::test]
async fn newest_home_refresh_replaces_even_a_completed_unconsumed_result() {
    let wake = WakeSignal::default();
    let mut home = HomeState::default();
    home.start_refresh(async { tiles("old") }, wake.clone());
    timeout(Duration::from_secs(1), wake.wait()).await.unwrap();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    home.start_refresh(
        async move {
            release_rx.await.unwrap();
            tiles("new")
        },
        wake.clone(),
    );
    assert!(home.take_refresh().is_none());
    release_tx.send(()).unwrap();
    timeout(Duration::from_secs(1), wake.wait()).await.unwrap();
    let result = home.take_refresh().unwrap().unwrap();
    assert_eq!(result[0].id.as_deref(), Some("new"));
    assert!(home.take_refresh().is_none());
}

#[compio::test]
async fn logout_page_reset_cancels_refresh_and_discards_old_account_tiles() {
    let wake = WakeSignal::default();
    let mut browse = BrowseController::default();
    let (started_tx, started_rx) = oneshot::channel();
    let (mut release_tx, release_rx) = oneshot::channel::<()>();
    browse.home.start_refresh(
        async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            tiles("old-account")
        },
        wake.clone(),
    );
    started_rx.await.unwrap();
    browse.reset_pages();
    timeout(Duration::from_secs(1), release_tx.cancellation())
        .await
        .unwrap();
    assert!(browse.home.take_refresh().is_none());
    browse
        .home
        .start_refresh(async { tiles("old-account") }, wake.clone());
    timeout(Duration::from_secs(1), wake.wait()).await.unwrap();
    browse.reset_pages();
    assert!(browse.home.take_refresh().is_none());
    assert!(
        browse
            .home
            .tiles
            .iter()
            .all(|tile| tile.id.as_deref() != Some("old-account"))
    );
}
