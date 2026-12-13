use super::App;
use super::Page;
use super::api::ApiState;
use super::cover_state::CoverFetchState;
use super::owned_task::spawn_shared;
use super::playlist::PlaylistFetchSlot;
use super::playlist::PlaylistFetchTask;
use super::playlist::PlaylistPageKind;
use super::playlist::PlaylistState;
use super::playlist::fetch_daily_recommend_page;
use super::playlist::fetch_playlist_page;
use super::response::first_non_empty;
use super::response::parse_value_as_string;
use super::response::response_code;
use super::roam::fetch_private_roam_page;
use crate::render::wake::WakeSignal;
use crate::status;
use compio::runtime::JoinHandle;
use cria::ApiResponse;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use futures::FutureExt;
use serde_json::Value;
use std::time::Duration;

const HOME_REFRESH_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) struct HomeTile {
    pub(crate) id: Option<String>,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) cover: CoverFetchState,
    /// Loaded only after the final tile list is known. Loading while building
    /// the 24-card candidate list wasted work on tiles that were then dropped.
    cover_url: Option<String>,
}

impl HomeTile {
    fn placeholder_daily() -> Self {
        Self {
            id: Some(HOME_DAILY_RECOMMEND_TILE_ID.to_string()),
            title: "每日推荐".to_string(),
            subtitle: String::new(),
            cover: CoverFetchState::default(),
            cover_url: None,
        }
    }

    pub(super) fn from_recommendation(
        id: Option<String>,
        title: String,
        subtitle: String,
        cover_url: Option<String>,
    ) -> Self {
        Self {
            id,
            title,
            subtitle,
            cover: CoverFetchState::default(),
            cover_url,
        }
    }
}

fn load_home_tile_covers(api: &ApiState, tiles: &mut [HomeTile]) {
    for tile in tiles {
        // 漫游使用本地队列的歌曲封面，由 sync_home_roam_tile_cover 同步。
        if let Some(url) = tile.cover_url.take()
            && tile.id.as_deref() != Some(HOME_PRIVATE_ROAM_TILE_ID)
        {
            tile.cover.load(api.clone(), url);
        }
    }
}

pub(crate) struct HomeState {
    pub(crate) focused_idx: usize,
    pub(super) columns: usize,
    pub(crate) tiles: Vec<HomeTile>,
    pub(super) scroll_row_offset: usize,
    pub(super) visible_rows: usize,
    // HomeTile 持有不可复制的封面状态，直接拥有任务并移动结果，不克隆整个首页。
    refresh: Option<JoinHandle<Option<Vec<HomeTile>>>>,
}

impl Default for HomeState {
    fn default() -> Self {
        Self {
            focused_idx: 0,
            columns: 1,
            // 启动预算耗尽时可能没有首页事件，固定入口不能等网络补齐。
            tiles: prioritize_home_tiles(Vec::new(), false),
            scroll_row_offset: 0,
            visible_rows: 1,
            refresh: None,
        }
    }
}

impl HomeState {
    fn start_refresh(
        &mut self,
        request: impl Future<Output = Vec<HomeTile>> + 'static,
        wake: WakeSignal,
    ) {
        // 替换句柄即取消前一代；登出时 reset_pages 整体丢弃 HomeState。
        self.refresh = Some(compio::runtime::spawn(async move {
            let result = compio::time::timeout(HOME_REFRESH_TIMEOUT, request)
                .await
                .ok();
            wake.notify();
            result
        }));
    }

    fn take_refresh(&mut self) -> Option<Result<Vec<HomeTile>, &'static str>> {
        let completed = self.refresh.as_mut()?.now_or_never()?;
        self.refresh = None;
        Some(match completed {
            Ok(Some(tiles)) => Ok(tiles),
            Ok(None) => Err(status::localized(
                "推荐歌单刷新超时",
                "Home recommendation refresh timed out",
            )),
            Err(_) => Err(status::localized(
                "推荐歌单刷新任务异常退出",
                "Home recommendation refresh task failed",
            )),
        })
    }

    fn total_virtual_rows(&self) -> usize {
        if self.tiles.is_empty() {
            return 0;
        }

        let columns = self.columns.max(1);
        let last_virtual = home_tile_real_to_virtual_index(self.tiles.len() - 1, columns);
        last_virtual / columns + 1
    }

    pub(super) fn max_scroll_row_offset(&self) -> usize {
        self.total_virtual_rows()
            .saturating_sub(self.visible_rows.max(1))
    }

    pub(super) fn clamp_scroll_row_offset(&mut self) {
        self.scroll_row_offset = self.scroll_row_offset.min(self.max_scroll_row_offset());
    }

    pub(super) fn ensure_focus_visible(&mut self) {
        if self.tiles.is_empty() {
            self.focused_idx = 0;
            self.scroll_row_offset = 0;
            return;
        }

        self.focused_idx = self.focused_idx.min(self.tiles.len() - 1);
        let columns = self.columns.max(1);
        let focused_row = home_tile_real_to_virtual_index(self.focused_idx, columns) / columns;
        let visible_rows = self.visible_rows.max(1);

        if focused_row < self.scroll_row_offset {
            self.scroll_row_offset = focused_row;
        } else {
            let bottom_row = self
                .scroll_row_offset
                .saturating_add(visible_rows.saturating_sub(1));
            if focused_row > bottom_row {
                self.scroll_row_offset = focused_row.saturating_add(1).saturating_sub(visible_rows);
            }
        }

        self.clamp_scroll_row_offset();
    }

    pub(crate) fn set_columns(&mut self, columns: usize) {
        self.columns = columns.max(1);
        self.ensure_focus_visible();
    }

    pub(crate) fn set_visible_rows(&mut self, visible_rows: usize) {
        self.visible_rows = visible_rows.max(1);
        self.ensure_focus_visible();
    }

    pub(crate) fn effective_scroll_row_offset(&self) -> usize {
        self.scroll_row_offset.min(self.max_scroll_row_offset())
    }

    fn focused_tile(&self) -> Option<&HomeTile> {
        self.tiles.get(self.focused_idx)
    }

    fn set_tiles(&mut self, mut tiles: Vec<HomeTile>) {
        // Roam 事件可能早于 Home。交接已就绪或仍在途的封面；只有曲目 URL 改变才重取。
        let is_roam = |tile: &&mut HomeTile| tile.id.as_deref() == Some(HOME_PRIVATE_ROAM_TILE_ID);
        if let Some(previous) = self.tiles.iter_mut().find(is_roam)
            && let Some(next) = tiles.iter_mut().find(is_roam)
        {
            next.cover = std::mem::take(&mut previous.cover);
        }
        // 取结果抵达时的选择，而非发起刷新时的选择。雷达首次补齐 ID 前只能认固定标题。
        self.focused_idx = self
            .focused_tile()
            .and_then(|focused| match &focused.id {
                Some(id) => tiles.iter().position(|tile| tile.id.as_ref() == Some(id)),
                None if HOME_PINNED_TITLES.contains(&focused.title.as_str()) => {
                    tiles.iter().position(|tile| tile.title == focused.title)
                }
                None => None,
            })
            .unwrap_or(0);
        self.tiles = tiles;
        self.ensure_focus_visible();
    }

    fn hide_more_recommendations(&mut self) {
        // 同时丢弃尚未消费的已完成结果，保留三块固定磁贴已有的 ID 和封面任务。
        self.refresh = None;
        self.tiles.truncate(HOME_PINNED_TITLES.len());
        if self.focused_idx >= self.tiles.len() {
            self.focused_idx = 0;
        }
        self.ensure_focus_visible();
    }

    pub(super) fn focus_next(&mut self) {
        if self.tiles.is_empty() {
            return;
        }
        self.focused_idx = (self.focused_idx + 1) % self.tiles.len();
        self.ensure_focus_visible();
    }

    pub(super) fn focus_prev(&mut self) {
        if self.tiles.is_empty() {
            return;
        }
        self.focused_idx = if self.focused_idx == 0 {
            self.tiles.len() - 1
        } else {
            self.focused_idx - 1
        };
        self.ensure_focus_visible();
    }

    pub(super) fn focus_left(&mut self) {
        self.focus_prev();
    }

    pub(super) fn focus_right(&mut self) {
        self.focus_next();
    }

    pub(super) fn focus_up(&mut self) {
        if self.tiles.is_empty() {
            return;
        }

        let step = self.columns.max(1);
        let focused_virtual = home_tile_real_to_virtual_index(self.focused_idx, step);
        if focused_virtual < step {
            return;
        }

        let focused_row = focused_virtual / step;
        let target_virtual = focused_virtual - step;
        if let Some(target) =
            home_tile_virtual_to_real_index(target_virtual, step, self.tiles.len())
        {
            let is_top_edge = focused_row == self.scroll_row_offset;
            self.focused_idx = target;
            if is_top_edge && self.scroll_row_offset > 0 {
                self.scroll_row_offset -= 1;
            }
            self.ensure_focus_visible();
        }
    }

    pub(super) fn focus_down(&mut self) {
        if self.tiles.is_empty() {
            return;
        }

        let step = self.columns.max(1);
        let focused_virtual = home_tile_real_to_virtual_index(self.focused_idx, step);
        let focused_row = focused_virtual / step;
        let target_virtual = focused_virtual.saturating_add(step);

        if let Some(target) =
            home_tile_virtual_to_real_index(target_virtual, step, self.tiles.len())
        {
            let bottom_edge_row = self
                .scroll_row_offset
                .saturating_add(self.visible_rows.max(1).saturating_sub(1));
            let is_bottom_edge = focused_row >= bottom_edge_row;
            self.focused_idx = target;
            if is_bottom_edge {
                self.scroll_row_offset = self
                    .scroll_row_offset
                    .saturating_add(1)
                    .min(self.max_scroll_row_offset());
            }
            self.ensure_focus_visible();
        }
    }
}

pub(super) const HOME_DAILY_RECOMMEND_TILE_ID: &str = "__cnm_daily_recommend_songs__";

pub(super) const HOME_PRIVATE_ROAM_TILE_ID: &str = "__cnm_private_roam__";

const HOME_PINNED_TITLES: [&str; 3] = ["每日推荐", "私人雷达", "私人漫游"];

fn home_tile_real_to_virtual_index(index: usize, columns: usize) -> usize {
    let cols = columns.max(1);
    if cols <= 3 || index < 3 {
        index
    } else {
        index.saturating_add(cols - 3)
    }
}

fn home_tile_virtual_to_real_index(
    virtual_index: usize,
    columns: usize,
    tile_len: usize,
) -> Option<usize> {
    let cols = columns.max(1);

    if cols <= 3 {
        return (virtual_index < tile_len).then_some(virtual_index);
    }

    if virtual_index < 3 {
        return (virtual_index < tile_len).then_some(virtual_index);
    }

    if virtual_index < cols {
        return None;
    }

    let real_index = virtual_index.saturating_sub(cols - 3);
    (real_index < tile_len).then_some(real_index)
}

struct RecommendCard {
    pub(super) id: Option<String>,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) cover_url: Option<String>,
}

pub(super) fn home_daily_song_items(body: &Value) -> Option<&[Value]> {
    body.pointer("/data/dailySongs")
        .and_then(|value| value.as_array().map(Vec::as_slice))
        .or_else(|| {
            body.get("dailySongs")
                .and_then(|value| value.as_array().map(Vec::as_slice))
        })
        .or_else(|| {
            body.pointer("/recommend")
                .and_then(|value| value.as_array().map(Vec::as_slice))
        })
        .or_else(|| {
            body.pointer("/data/recommend")
                .and_then(|value| value.as_array().map(Vec::as_slice))
        })
}

fn normalize_home_pinned_title(title: &str) -> Option<&'static str> {
    let compact: String = title.chars().filter(|ch| !ch.is_whitespace()).collect();

    if compact.contains("私人漫游") {
        return Some("私人漫游");
    }
    if compact.contains("私人雷达") {
        return Some("私人雷达");
    }
    if compact.contains("每日推荐") {
        return Some("每日推荐");
    }

    None
}

/// 歌单封面（私人雷达 tile 用）。
async fn fetch_playlist_cover_url(api: &mut ApiState, playlist_id: &str) -> Option<String> {
    let response = api.playlist_detail(playlist_id).await.ok()?;
    if response_code(&response) != 200 {
        return None;
    }

    if let Some(playlist) = response.body.get("playlist")
        && let Some(cover_url) = first_non_empty(playlist, &["/coverImgUrl", "/picUrl"])
    {
        return Some(cover_url);
    }

    response
        .body
        .pointer("/playlist/tracks")
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|track| first_non_empty(track, &["/al/picUrl", "/album/picUrl"]))
        .map(|s| s.to_string())
}

/// 首页推荐 tile：网络只补固定入口的 ID、封面与额外推荐。
pub(super) async fn fetch_home_tiles(api: &mut ApiState, show_more: bool) -> Vec<HomeTile> {
    let mut daily_tile = HomeTile::placeholder_daily();
    if let Ok(response) = api.recommend_songs().await
        && response_code(&response) == 200
        && let Some(songs) = home_daily_song_items(&response.body)
        && let Some(cover_url) = songs
            .iter()
            .find_map(|item| first_non_empty(item, &["/al/picUrl", "/album/picUrl"]))
    {
        daily_tile.cover_url = Some(cover_url);
    }

    let mut cards = Vec::new();

    if let Ok(response) = api.recommend_resource().await {
        cards = parse_recommend_cards(&response, 24);
    }

    if cards.is_empty()
        && let Ok(response) = api.personalized(24).await
    {
        cards = parse_personalized_cards(&response, 24);
    }

    let mut tiles = Vec::with_capacity(cards.len().saturating_add(1));
    tiles.push(daily_tile);

    for card in cards {
        let pinned_title = normalize_home_pinned_title(&card.title);
        if pinned_title == Some("每日推荐") {
            continue;
        }

        let mut tile =
            HomeTile::from_recommendation(card.id, card.title, card.subtitle, card.cover_url);

        if pinned_title == Some("私人雷达")
            && let Some(playlist_id) = tile.id.as_deref()
            && let Some(cover_url) = fetch_playlist_cover_url(api, playlist_id).await
        {
            tile.cover_url = Some(cover_url);
        }

        if pinned_title == Some("私人漫游") {
            tile.id = Some(HOME_PRIVATE_ROAM_TILE_ID.to_string());
        }

        tiles.push(tile);
    }

    let mut tiles = prioritize_home_tiles(tiles, show_more);
    load_home_tile_covers(api, &mut tiles);
    tiles
}

pub(super) fn prioritize_home_tiles(mut tiles: Vec<HomeTile>, show_more: bool) -> Vec<HomeTile> {
    let mut pinned = Vec::with_capacity(HOME_PINNED_TITLES.len());

    for target in HOME_PINNED_TITLES {
        if let Some(index) = tiles
            .iter()
            .position(|tile| normalize_home_pinned_title(&tile.title) == Some(target))
        {
            let mut tile = tiles.remove(index);
            tile.title = target.to_string();
            tile.subtitle.clear();
            pinned.push(tile);
            continue;
        }

        if target == "每日推荐" {
            pinned.push(HomeTile::placeholder_daily());
        } else {
            let tile_id = if target == "私人漫游" {
                Some(HOME_PRIVATE_ROAM_TILE_ID.to_string())
            } else {
                None
            };
            pinned.push(HomeTile::from_recommendation(
                tile_id,
                target.to_string(),
                String::new(),
                None,
            ));
        }
    }

    if show_more {
        pinned.extend(tiles);
    }

    pinned
}

fn parse_recommend_cards(response: &ApiResponse, limit: usize) -> Vec<RecommendCard> {
    response
        .body
        .get("recommend")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("name")
                        .and_then(|value| value.as_str())?
                        .to_string();
                    let subtitle = first_non_empty(item, &["/copywriter", "/creator/nickname"])
                        .unwrap_or_else(|| "推荐歌单".to_string());
                    Some(RecommendCard {
                        id: parse_value_as_string(item.get("id")),
                        title,
                        subtitle,
                        cover_url: first_non_empty(item, &["/picUrl", "/coverImgUrl"]),
                    })
                })
                .take(limit.max(1))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_personalized_cards(response: &ApiResponse, limit: usize) -> Vec<RecommendCard> {
    response
        .body
        .get("result")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("name")
                        .and_then(|value| value.as_str())?
                        .to_string();
                    let subtitle = first_non_empty(item, &["/copywriter", "/creator/nickname"])
                        .unwrap_or_else(|| "推荐歌单".to_string());
                    Some(RecommendCard {
                        id: parse_value_as_string(item.get("id")),
                        title,
                        subtitle,
                        cover_url: first_non_empty(item, &["/picUrl", "/coverImgUrl"]),
                    })
                })
                .take(limit.max(1))
                .collect()
        })
        .unwrap_or_default()
}

impl App {
    pub(super) async fn handle_home_key(&mut self, key: KeyEvent) {
        if self.browse.home_sidebar.is_visible() {
            if crate::data::keymap::keybind_matches(
                crate::data::keymap::KEY_SIDEBAR_SECTION_PREV,
                key,
            ) {
                self.browse.home_sidebar.switch_section_prev();
                return;
            }
            if crate::data::keymap::keybind_matches(
                crate::data::keymap::KEY_SIDEBAR_SECTION_NEXT,
                key,
            ) {
                self.browse.home_sidebar.switch_section_next();
                return;
            }
            match key.code {
                KeyCode::Esc => {
                    self.browse.home_sidebar.expanded = false;
                    self.animate_home_sidebar();
                }
                KeyCode::Up | KeyCode::BackTab => self.browse.home_sidebar.focus_prev(),
                KeyCode::Down | KeyCode::Tab => {
                    let section = self.browse.home_sidebar.focused_section;
                    let len = self.browse.home_sidebar.section_len(section);
                    let at_end = len > 0 && self.browse.home_sidebar.focused_index + 1 == len;
                    if at_end && self.browse.home_sidebar.section_has_more(section) {
                        self.maybe_fetch_home_sidebar_page();
                    } else {
                        self.browse.home_sidebar.focus_next();
                        self.maybe_fetch_home_sidebar_page();
                    }
                }
                KeyCode::Enter => self.open_focused_home_sidebar_playlist(),
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Tab => self.browse.home.focus_next(),
            KeyCode::BackTab => self.browse.home.focus_prev(),
            KeyCode::Left => self.browse.home.focus_left(),
            KeyCode::Right => self.browse.home.focus_right(),
            KeyCode::Up => self.browse.home.focus_up(),
            KeyCode::Down => self.browse.home.focus_down(),
            KeyCode::Enter => self.enter_home_tile(),
            _ => {}
        }
    }

    pub(super) fn enter_home_tile(&mut self) {
        let Some(tile) = self.browse.home.focused_tile() else {
            return;
        };
        let title = tile.title.clone();
        let fallback_cover_url = tile.cover.url.clone();
        let Some(playlist_id) = tile.id.clone() else {
            status::info(self.lang_text("当前块暂无可用歌单", "This tile has no playlist"));
            return;
        };

        if playlist_id == HOME_PRIVATE_ROAM_TILE_ID && self.load_cached_private_roam_playlist() {
            self.playlist_return_page = Page::Home;
            self.playlist_section_return_snapshot = None;
            status::info(format!("{} {}", self.lang_text("已打开", "Opened"), title));
            self.open_browse_page(Page::Playlist);
            return;
        }

        let api = self.api.clone();
        let language = self.config.language;
        let task: PlaylistFetchTask = if playlist_id == HOME_DAILY_RECOMMEND_TILE_ID {
            Box::pin(async move { Some(fetch_daily_recommend_page(api, language).await) })
        } else if playlist_id == HOME_PRIVATE_ROAM_TILE_ID {
            let mode = self.browse.private_roam.mode;
            Box::pin(async move { Some(fetch_private_roam_page(api, language, mode).await) })
        } else {
            let liked_playlist_id = self.browse.home_sidebar.liked_playlist_id.clone();
            let user_id = self.browse.home_sidebar.user_id.clone();
            Box::pin(async move {
                Some(
                    fetch_playlist_page(
                        api,
                        language,
                        playlist_id,
                        fallback_cover_url,
                        liked_playlist_id,
                        user_id,
                    )
                    .await,
                )
            })
        };
        self.dispatch_home_playlist_fetch(title, task, PlaylistPageKind::Playlist);
    }

    /// 首页磁贴和侧栏共用入口：先切占位页，网络结果统一由 tick 搬运。
    /// `kind` 决定占位文案与成功提示（侧栏收藏的专辑走专辑页）。
    pub(super) fn dispatch_home_playlist_fetch(
        &mut self,
        title: String,
        task: PlaylistFetchTask,
        kind: PlaylistPageKind,
    ) {
        status::info(format!(
            "{} {}",
            self.lang_text("正在加载", "Loading"),
            title
        ));
        self.browse.playlist.cancel_pagination();
        self.browse.playlist = PlaylistState::placeholder(
            title,
            match kind {
                PlaylistPageKind::Album => self.lang_text("正在加载专辑…", "Loading album…"),
                PlaylistPageKind::Playlist => self.lang_text("正在加载歌单…", "Loading playlist…"),
            }
            .to_string(),
        );
        self.playlist_return_page = Page::Home;
        self.playlist_section_return_snapshot = None;
        self.downloads.page_kind = kind;
        self.browse.playlist_fetch = Some(PlaylistFetchSlot {
            kind,
            future: spawn_shared(task, self.wake.clone()),
        });
        self.open_browse_page(Page::Playlist);
    }

    fn invalidate_home_tile_hits(&mut self) {
        // 首页侧栏的双击序号单独编码，不影响侧栏和其他页面的连击。
        if let Some((_, Page::Home, index)) = self.last_content_click
            && index < self.browse.home.tiles.len()
        {
            self.last_content_click = None;
        }
        self.home_tile_hits.clear();
    }

    pub(super) fn refresh_home_recommendations(&mut self) {
        if !self.config.home_more_recommend {
            self.invalidate_home_tile_hits();
            self.browse.home.hide_more_recommendations();
            return;
        }
        let mut api = self.api.clone();
        self.browse.home.start_refresh(
            async move { fetch_home_tiles(&mut api, true).await },
            self.wake.clone(),
        );
    }

    pub(super) fn tick_home_recommendations(&mut self) {
        match self.browse.home.take_refresh() {
            Some(Ok(tiles)) => self.apply_home_tiles(tiles),
            Some(Err(message)) => status::error(message),
            None => {}
        }
    }

    /// 应用首页推荐 tile（首页刷新与启动初始化共用）。
    pub(super) fn apply_home_tiles(&mut self, tiles: Vec<HomeTile>) {
        self.invalidate_home_tile_hits();
        self.browse.home.set_tiles(tiles);
        // 私人漫游 tile 封面：未播放过时为首歌封面，播放后为最后播放歌曲的封面
        self.sync_home_roam_tile_cover();
    }
}

#[cfg(test)]
mod tests;
