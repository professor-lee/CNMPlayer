use super::super::cover_state::CoverFetchState;
use super::super::search_controller::SearchController;
use super::super::search_controller::SearchItem;
use super::super::search_controller::SearchItemKind;
use super::SEARCH_RESULT_PAGE_SIZE;
use super::SearchError;
use super::SearchPage;
use super::SearchRequest;
use super::SearchScope;
use super::merge_mixed_search;
use super::parse_search_page;
use super::search_response;
use crate::data::config::Language;
use crate::render::wake::WakeSignal;
use cria::ApiResponse;
use futures::channel::oneshot;
use serde_json::Value;
use serde_json::json;
use std::future::pending;
use std::future::ready;
use std::time::Duration;

fn item(kind: SearchItemKind, label: &str) -> SearchItem {
    SearchItem {
        kind,
        left_label: label.to_string(),
        right_label: String::new(),
        song_id: None,
        album_id: None,
        playlist_id: None,
        artist_id: None,
        title: None,
        artist: None,
        album: None,
        cover_url: None,
        duration_ms: None,
        cover: CoverFetchState::default(),
    }
}

#[test]
fn mixed_sections_cache_rows_and_ordinals() {
    let mut state = SearchController::default();
    state.set_results(
        vec![
            item(SearchItemKind::Artist, "a1"),
            item(SearchItemKind::Artist, "a2"),
            item(SearchItemKind::Song, "s1"),
            item(SearchItemKind::Playlist, "p1"),
        ],
        0,
        false,
    );
    state.set_viewport(20, true);
    assert_eq!(state.item_start_row(0), 0);
    assert_eq!(state.item_start_row(1), 4);
    assert_eq!(state.item_start_row(2), 8);
    assert_eq!(state.item_start_row(3), 10);
    assert_eq!(state.item_ordinal(2), 1);
    assert_eq!(state.item_ordinal(3), 1);
}

#[test]
fn appended_song_section_tracks_card_and_compact_layouts() {
    let mut state = SearchController::default();
    state.set_results(vec![item(SearchItemKind::Artist, "a")], 1, true);
    state.set_viewport(8, true);
    assert_eq!(
        state.append_results(vec![item(SearchItemKind::Song, "s")]),
        1
    );
    assert_eq!(state.item_start_row(1) + state.divider_rows(1), 5);
    state.set_viewport(8, false);
    assert_eq!(state.item_start_row(1) + state.divider_rows(1), 2);
}

#[test]
fn resize_and_focus_keep_visible_range_deterministic() {
    let mut state = SearchController::default();
    state.set_results(
        (0..8)
            .map(|i| item(SearchItemKind::Song, &format!("s{i}")))
            .collect(),
        0,
        false,
    );
    state.set_viewport(3, false);
    state.set_focus(6);
    assert_eq!(state.effective_scroll_rows(), 4);
    assert_eq!(state.visible_range(4, 7), 4..7);
    state.set_viewport(2, false);
    assert_eq!(state.effective_scroll_rows(), 5);
}

fn response(body: Value) -> ApiResponse {
    ApiResponse {
        status: 200,
        body,
        cookie: Vec::new(),
    }
}

fn page(labels: &[&str], next_offset: usize, has_more: bool) -> SearchPage {
    SearchPage {
        items: labels
            .iter()
            .map(|label| item(SearchItemKind::Song, label))
            .collect(),
        next_offset,
        has_more,
        ..SearchPage::default()
    }
}

async fn wait_for_result(wake: &WakeSignal) {
    compio::time::timeout(Duration::from_secs(1), wake.wait())
        .await
        .expect("search did not wake the UI");
}

#[compio::test]
async fn replacing_a_completed_query_discards_its_unconsumed_result() {
    let mut state = SearchController::default();
    let wake = WakeSignal::default();
    assert!(state.begin_query("old".into(), "old", SearchScope::Mixed));
    state.start(
        SearchRequest::First,
        wake.clone(),
        ready(Ok(page(&["old"], 1, false))),
    );
    wait_for_result(&wake).await;
    assert!(state.begin_query("new".into(), "new", SearchScope::Mixed));
    assert!(state.poll(true).is_none());
    state.start(
        SearchRequest::First,
        wake.clone(),
        ready(Ok(page(&["new"], 1, false))),
    );
    wait_for_result(&wake).await;
    let (request, result) = state.poll(true).unwrap();
    assert!(state.apply_page(request, result.unwrap()).is_none());
    assert_eq!(state.results()[0].left_label, "new");
    assert!(state.poll(true).is_none());
}

#[compio::test]
async fn equivalent_inflight_query_keeps_the_original_task_and_leaving_cancels_it() {
    let mut state = SearchController::default();
    let (mut tx, rx) = oneshot::channel::<()>();
    assert!(state.begin_query("name@author".into(), "name", SearchScope::Author));
    state.start(SearchRequest::First, WakeSignal::default(), async move {
        rx.await.map_err(|_| SearchError::Interrupted)?;
        Ok(page(&["artist"], 1, false))
    });
    assert!(!state.begin_query("name @artist".into(), "name", SearchScope::Author));
    assert!(state.poll(true).is_none());
    assert!(!tx.is_canceled());
    assert!(state.poll(false).is_none());
    compio::time::timeout(Duration::from_secs(1), tx.cancellation())
        .await
        .expect("leaving the search page must drop its fetch");
    assert!(state.poll(true).is_none());
}

#[compio::test]
async fn account_reset_drops_pending_work_and_rejects_a_ready_page() {
    let wake = WakeSignal::default();
    let mut state = SearchController::default();
    state.set_results(vec![item(SearchItemKind::Song, "old")], 1, true);
    let request = state.advance(1).unwrap();
    state.start(
        request,
        wake.clone(),
        ready(Ok(page(&["old page"], 2, false))),
    );
    wait_for_result(&wake).await;
    let old_generation = state.generation();
    state = SearchController::default();
    assert_ne!(state.generation(), old_generation);
    assert!(state.poll(true).is_none());
    assert!(state.is_empty());
    assert!(!state.has_more);
}

#[compio::test]
async fn stale_pagination_cannot_append_to_a_new_list_generation() {
    let wake = WakeSignal::default();
    let mut state = SearchController::default();
    state.set_results(vec![item(SearchItemKind::Song, "first")], 1, true);
    let request = state.advance(1).unwrap();
    state.start(request, wake.clone(), ready(Ok(page(&["late"], 2, false))));
    wait_for_result(&wake).await;
    state.append_results(vec![item(SearchItemKind::Song, "newer")]);
    assert!(state.poll(true).is_none());
    assert_eq!(state.results()[1].left_label, "newer");
    assert_eq!(state.focused_idx, 0);
}

#[compio::test]
async fn prefetch_and_repeated_page_down_share_one_request_and_keep_the_remainder() {
    let wake = WakeSignal::default();
    let mut state = SearchController::default();
    state.set_results(page(&["a", "b", "c"], 3, true).items, 3, true);
    state.set_viewport(2, false);
    let request = state.advance(2).unwrap();
    assert_eq!(
        request,
        SearchRequest::More {
            offset: 3,
            advance: 0
        }
    );
    state.start(
        request,
        wake.clone(),
        ready(Ok(page(&["d", "e", "f", "g"], 7, true))),
    );
    assert!(state.advance(2).is_none());
    assert!(state.advance(1).is_none());
    assert_eq!(state.focused_idx, 2);
    wait_for_result(&wake).await;
    let (request, result) = state.poll(true).unwrap();
    assert!(state.apply_page(request, result.unwrap()).is_none());
    assert_eq!(state.focused_idx, 5);
    assert_eq!(state.results()[state.focused_idx].left_label, "f");
    assert_eq!(state.effective_scroll_rows(), 4);
    assert_eq!(state.next_offset, 7);
}

#[compio::test]
async fn reversing_or_clicking_while_paging_does_not_steal_focus() {
    for click in [false, true] {
        let wake = WakeSignal::default();
        let mut state = SearchController::default();
        state.set_results(page(&["a", "b", "c"], 3, true).items, 3, true);
        let request = state.advance(5).unwrap();
        state.start(
            request,
            wake.clone(),
            ready(Ok(page(&["d", "e"], 5, false))),
        );
        if click {
            state.set_focus(0);
        } else {
            assert!(state.focus_prev());
        }
        let selected = state.focused_idx;
        wait_for_result(&wake).await;
        let (request, result) = state.poll(true).unwrap();
        assert!(state.apply_page(request, result.unwrap()).is_none());
        assert_eq!(state.focused_idx, selected);
        assert_eq!(state.results()[4].left_label, "e");
        assert!(!state.has_more);
    }
}

#[compio::test]
async fn failed_page_remains_retryable_without_mutating_results_or_cursor() {
    let wake = WakeSignal::default();
    let mut state = SearchController::default();
    state.set_results(page(&["a", "b"], 2, true).items, 2, true);
    let request = state.advance(2).unwrap();
    state.start(request, wake.clone(), ready(Err(SearchError::Timeout)));
    wait_for_result(&wake).await;
    assert!(matches!(
        state.poll(true),
        Some((_, Err(SearchError::Timeout)))
    ));
    assert!(state.poll(true).is_none());
    assert_eq!(state.focused_idx, 1);
    assert_eq!(state.next_offset, 2);
    assert_eq!(state.results()[1].left_label, "b");
    assert_eq!(state.advance(1), Some(request));
}

#[test]
fn continued_page_down_crosses_multiple_page_boundaries_without_skipping() {
    let mut state = SearchController::default();
    state.set_results(page(&["a", "b"], 2, true).items, 2, true);
    let request = state.advance(5).unwrap();
    let next = state
        .apply_page(request, page(&["c", "d"], 4, true))
        .unwrap();
    assert_eq!(
        next,
        SearchRequest::More {
            offset: 4,
            advance: 2
        }
    );
    assert!(
        state
            .apply_page(next, page(&["e", "f"], 6, false))
            .is_none()
    );
    assert_eq!(state.results()[state.focused_idx].left_label, "f");
    assert!(state.advance(1).is_none());
}

#[test]
fn mixed_search_preserves_section_order_and_the_song_only_cursor() {
    let songs = vec![json!({"name":"song", "id":1}); SEARCH_RESULT_PAGE_SIZE];
    let page = merge_mixed_search(
        Ok(response(json!({"result":{"songs":songs}}))),
        Ok(response(json!({"result":{"artists":[{"name":"artist"}]}}))),
        Ok(response(json!({"result":{"playlists":[{"name":"list"}]}}))),
    )
    .unwrap();
    assert_eq!(page.items[0].kind, SearchItemKind::Artist);
    assert_eq!(page.items[1].kind, SearchItemKind::Playlist);
    assert_eq!(page.items[2].kind, SearchItemKind::Song);
    assert_eq!(page.next_offset, SEARCH_RESULT_PAGE_SIZE);
    assert!(page.has_more);
}

#[test]
fn mixed_auxiliary_timeout_is_local_but_song_failure_is_fatal() {
    let page = merge_mixed_search(
        Ok(response(json!({"result":{"songs":[{"name":"song"}]}}))),
        Err(SearchError::Timeout),
        Ok(response(json!({"result":{"playlists":[{"name":"list"}]}}))),
    )
    .unwrap();
    assert_eq!(page.items[0].kind, SearchItemKind::Playlist);
    assert_eq!(page.items[1].kind, SearchItemKind::Song);
    assert_eq!(page.next_offset, 1);
    assert!(!page.has_more);
    assert!(matches!(
        page.warnings.as_slice(),
        [(SearchScope::Author, SearchError::Timeout)]
    ));
    assert!(matches!(
        merge_mixed_search(
            Err(SearchError::Timeout),
            Ok(response(json!({}))),
            Ok(response(json!({}))),
        ),
        Err(SearchError::Timeout)
    ));
}

#[test]
fn followed_author_cursor_counts_unparseable_rows_and_honors_explicit_end() {
    let page = parse_search_page(
        &response(json!({"data":[{"id":1},{"id":2,"name":"valid"}],"hasMore":true})),
        "",
        SearchScope::Author,
        100,
    );
    assert_eq!(page.items[0].artist_id.as_deref(), Some("2"));
    assert_eq!(page.next_offset, 102);
    assert!(page.has_more);
    let last = parse_search_page(
        &response(json!({"data":[{"name":"last"}],"hasMore":false,"count":999})),
        "",
        SearchScope::Author,
        page.next_offset,
    );
    assert_eq!(last.next_offset, 103);
    assert!(!last.has_more);
}

#[compio::test]
async fn hung_request_times_out_and_api_errors_use_the_selected_language() {
    let timed_out = search_response(Duration::from_millis(1), pending()).await;
    assert!(matches!(timed_out, Err(SearchError::Timeout)));
    assert_eq!(SearchError::Timeout.message(Language::Zh), "请求超时");
    assert_eq!(
        SearchError::Timeout.message(Language::En),
        "Request timed out"
    );
    let rejected = search_response(
        Duration::from_secs(1),
        ready(Ok(response(json!({"code":503})))),
    )
    .await;
    let Err(error) = rejected else {
        panic!("business failure must not be parsed as empty results");
    };
    assert_eq!(error.message(Language::Zh), "请求失败(503): 未知错误");
    assert_eq!(
        error.message(Language::En),
        "Request failed(503): Unknown error"
    );
    let rejected = search_response(
        Duration::from_secs(1),
        ready(Ok(response(json!({"code":429,"msg":"rate limited"})))),
    )
    .await;
    let Err(error) = rejected else {
        panic!("business failure must preserve its reason");
    };
    assert_eq!(
        error.message(Language::En),
        "Request failed(429): rate limited"
    );
}
