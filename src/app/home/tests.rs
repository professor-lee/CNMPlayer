use super::HomeState;
use super::HomeTile;
use crate::app::browse_controller::BrowseController;
use crate::render::wake::WakeSignal;
use compio::time::timeout;
use futures::channel::oneshot;
use std::time::Duration;

fn tiles(id: &str) -> Vec<HomeTile> {
    vec![HomeTile::from_recommendation(
        Some(id.to_owned()),
        id.to_owned(),
        String::new(),
        None,
    )]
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
