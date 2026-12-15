use super::api::ApiState;
use super::owned_task::peek_shared;
use super::owned_task::spawn_shared;
use super::playlist::PlaylistPageFetch;
use super::playlist::PlaylistPageFetchFuture;
use super::playlist::PlaylistPageTask;
use super::playlist::fetch_playlist_tracks_page;
use crate::data::playback_session::PlaylistCursor;
use cria::ApiResponse;
use cria::PlaylistSnapshot;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::rc::Rc;

/// Browsing and playback share one source-bound cursor and one cancellable request.
#[derive(Clone)]
pub(super) struct PlaylistPagination(Rc<RefCell<PaginationState>>);

struct PaginationState {
    cursor: PlaylistCursor,
    // 单独共享快照槽，续页任务不能持有包含它自身取消句柄的 PaginationState。
    snapshot: Rc<OnceCell<PlaylistSnapshot>>,
    pending: Option<PlaylistPageFetchFuture>,
    attempted_offset: Option<usize>,
}

/// 已打开的歌单不再轮询详情。旧存档只有游标，首次续页时才补快照；
/// 即使后续歌曲详情请求失败，也能用同一批 ID 重试该页。
async fn page_snapshot(
    slot: &OnceCell<PlaylistSnapshot>,
    detail: impl Future<Output = anyhow::Result<ApiResponse>>,
) -> Result<&PlaylistSnapshot, String> {
    if let Some(snapshot) = slot.get() {
        return Ok(snapshot);
    }
    let response = detail.await.map_err(|err| err.to_string())?;
    let snapshot = PlaylistSnapshot::from_detail(&response).map_err(|err| err.to_string())?;
    Ok(slot.get_or_init(|| snapshot))
}

impl PlaylistPagination {
    pub(super) fn restore(cursor: PlaylistCursor) -> Self {
        Self::new(cursor, OnceCell::new())
    }

    pub(super) fn opened(
        source_id: String,
        next_offset: usize,
        snapshot: PlaylistSnapshot,
    ) -> Self {
        let total = snapshot.len();
        Self::new(
            PlaylistCursor {
                source_id,
                next_offset,
                total_tracks: Some(total),
                has_more: next_offset < total,
            },
            OnceCell::from(snapshot),
        )
    }

    fn new(cursor: PlaylistCursor, snapshot: OnceCell<PlaylistSnapshot>) -> Self {
        Self(Rc::new(RefCell::new(PaginationState {
            cursor,
            snapshot: Rc::new(snapshot),
            pending: None,
            attempted_offset: None,
        })))
    }

    /// 重开播放来源时沿用队列的游标和已有快照；从存档恢复的空槽可复用本次详情。
    pub(super) fn reopen(&self, opened: &Self) -> Option<Self> {
        if self.same_source(opened) {
            return Some(self.clone());
        }
        let mut state = self.0.borrow_mut();
        let opened = opened.0.borrow();
        if state.cursor.source_id != opened.cursor.source_id {
            return None;
        }
        if state.snapshot.get().is_none()
            && let Some(snapshot) = opened.snapshot.get()
        {
            state.snapshot.get_or_init(|| snapshot.clone());
            state.cursor.total_tracks = Some(snapshot.len());
            state.cursor.has_more = state.cursor.next_offset < snapshot.len();
        }
        Some(self.clone())
    }

    pub(super) fn same_source(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn cursor(&self) -> PlaylistCursor {
        self.0.borrow().cursor.clone()
    }

    pub(super) fn has_more(&self) -> bool {
        self.0.borrow().cursor.has_more
    }

    pub(super) fn is_pending(&self) -> bool {
        self.0.borrow().pending.is_some()
    }

    pub(super) fn cancel(&self) {
        let mut state = self.0.borrow_mut();
        state.pending = None;
        state.attempted_offset = None;
    }

    pub(super) fn prefetch(&self, api: ApiState) {
        let state = self.0.borrow();
        if state.attempted_offset == Some(state.cursor.next_offset) {
            return;
        }
        drop(state);
        self.request(api);
    }

    pub(super) fn request(&self, mut api: ApiState) {
        let mut state = self.0.borrow_mut();
        if state.pending.is_some() || !state.cursor.has_more {
            return;
        }
        state.attempted_offset = Some(state.cursor.next_offset);
        let wake = api.wake_signal();
        let slot = state.snapshot.clone();
        let source_id = state.cursor.source_id.clone();
        let offset = state.cursor.next_offset;
        let future = async move {
            let snapshot = page_snapshot(&slot, api.playlist_detail(&source_id)).await?;
            fetch_playlist_tracks_page(&api, source_id, offset, snapshot).await
        };
        let future: PlaylistPageTask = Box::pin(async move { Some(future.await) });
        state.pending = Some(spawn_shared(future, wake));
    }

    /// A shared response is consumed once; only its original source and offset may advance.
    pub(super) fn take_ready(&self) -> Option<Result<PlaylistPageFetch, String>> {
        let mut state = self.0.borrow_mut();
        let result = peek_shared(state.pending.as_ref()?).cloned()?;
        state.pending = None;
        if let Ok(page) = &result {
            if page.source_id != state.cursor.source_id || page.offset != state.cursor.next_offset {
                return None;
            }
            state.cursor.next_offset = page.next_offset;
            state.cursor.has_more = page.has_more;
            if let Some(snapshot) = state.snapshot.get() {
                state.cursor.total_tracks = Some(snapshot.len());
            }
        }
        Some(result)
    }
}

/// Append the same page to every live consumer of this source, never the current unrelated page.
pub(super) fn apply_page(
    pagination: &PlaylistPagination,
    page: PlaylistPageFetch,
    browse: &mut super::playlist::PlaylistState,
    playback_pagination: Option<&PlaylistPagination>,
    queue: &mut impl Extend<super::playback_controller::PlaybackTrack>,
) -> bool {
    let playing = playback_pagination.is_some_and(|pager| pager.same_source(pagination));
    if playing {
        queue.extend(
            page.tracks
                .iter()
                .filter_map(super::playback_controller::PlaybackTrack::from_playlist_track),
        );
    }
    if browse
        .pagination
        .as_ref()
        .is_some_and(|pager| pager.same_source(pagination))
    {
        browse.append_tracks(page.tracks);
        browse.total_tracks = pagination.cursor().total_tracks;
    }
    playing
}

#[cfg(test)]
mod tests;
