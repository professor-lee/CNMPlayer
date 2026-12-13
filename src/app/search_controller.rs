use super::App;
use super::Overlay;
use super::Page;
use super::api::ApiState;
use super::author::AuthorFetchTask;
use super::author::AuthorState;
use super::author::fetch_author_page_by_id;
use super::cover_state::CoverFetchState;
use super::input_controller::HitRect;
use super::next_list_generation;
use super::owned_task::spawn_shared;
use super::playlist::PlaylistFetchSlot;
use super::playlist::PlaylistFetchTask;
use super::playlist::PlaylistPageKind;
use super::playlist::PlaylistState;
use super::playlist::fetch_album_page;
use super::playlist::fetch_playlist_page;
use super::response::first_non_empty;
use super::response::parse_usize_value;
use super::response::parse_value_as_string;
use super::response::response_code;
use super::text::char_count;
use super::text::char_index_for_display_column;
use super::text::lang_text;
use super::tracks::format_duration;
use super::tracks::parse_artists;
use crate::data::config::Language;
use crate::render::motion::Curve;
use crate::render::wake::WakeSignal;
use crate::status;
use compio::runtime::JoinHandle;
use cria::ApiResponse;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use futures::channel::oneshot;
use serde_json::Value;
use std::ops::Range;
use std::time::Duration;
use std::time::Instant;

const SEARCH_RESULT_PAGE_SIZE: usize = 100;
const SEARCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 无后缀（混合）搜索里作者 / 歌单分区只取最相关的少量条目，不参与分页。
const MIXED_AUX_RESULT_LIMIT: usize = 5;

/// 搜索框滑出动画时长（time-based，与帧率解耦）
pub(super) const SEARCH_BOX_ANIM_DURATION: Duration = Duration::from_millis(180);

/// 搜索结果条目的种类。带后缀的搜索只产出单一种类；无后缀搜索混合作者 / 歌单 / 单曲。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchItemKind {
    Song,
    Album,
    Artist,
    Playlist,
}

/// 作者卡片的行数：上边框 + 头像两行 + 下边框。
pub(crate) const ARTIST_CARD_ROWS: usize = 4;

impl SearchItemKind {
    /// 行右侧的类型标签（与 `SearchScope` 的后缀同源，避免两处字面量）。
    /// 单曲行的右侧位让给时长，故为 None。
    pub(crate) fn tag(self) -> Option<&'static str> {
        let scope = self.scope();
        (scope != SearchScope::Single).then(|| scope.suffix())
    }

    /// 条目占用的行数：作者卡片 4 行，其余 1 行。
    pub(super) fn rows(self, card: bool) -> usize {
        if card && self == Self::Artist {
            ARTIST_CARD_ROWS
        } else {
            1
        }
    }

    pub(super) fn scope(self) -> SearchScope {
        match self {
            Self::Song => SearchScope::Single,
            Self::Album => SearchScope::Album,
            Self::Artist => SearchScope::Author,
            Self::Playlist => SearchScope::Playlist,
        }
    }
}

pub(crate) struct SearchItem {
    pub(crate) kind: SearchItemKind,
    pub(crate) left_label: String,
    pub(crate) right_label: String,
    pub(crate) song_id: Option<String>,
    pub(crate) album_id: Option<String>,
    pub(crate) playlist_id: Option<String>,
    pub(crate) artist_id: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) cover_url: Option<String>,
    pub(crate) duration_ms: Option<i64>,
    /// 作者条目的头像，复用封面管线。
    pub(crate) cover: CoverFetchState,
}

/// 搜索请求的作用域。`Mixed` 对应无后缀搜索（作者 + 歌单 + 单曲并发拉取后合并）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchScope {
    Mixed,
    Single,
    Album,
    Author,
    Playlist,
}

impl SearchScope {
    /// 带后缀的类型；`Mixed` 无后缀，不在此表。
    const SUFFIXED: [SearchScope; 4] = [Self::Single, Self::Album, Self::Author, Self::Playlist];

    pub(super) fn suffix(self) -> &'static str {
        match self {
            Self::Mixed => "",
            Self::Single => "@single",
            Self::Album => "@album",
            Self::Author => "@author",
            Self::Playlist => "@list",
        }
    }

    /// NCM cloudsearch 的 `type`；`Mixed` 首屏拆成多请求，没有单一 id。
    pub(super) fn search_type(self) -> Option<i32> {
        match self {
            Self::Mixed => None,
            Self::Single => Some(1),
            Self::Album => Some(10),
            Self::Author => Some(100),
            Self::Playlist => Some(1000),
        }
    }

    fn display_name(self, language: Language) -> &'static str {
        match self {
            Self::Mixed => lang_text(language, "综合", "Mixed"),
            Self::Single => lang_text(language, "单曲", "Songs"),
            Self::Album => lang_text(language, "专辑", "Albums"),
            Self::Author => lang_text(language, "作者", "Artists"),
            Self::Playlist => lang_text(language, "歌单", "Playlists"),
        }
    }
}

pub(super) fn parse_search_input(raw: &str) -> (String, SearchScope) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), SearchScope::Mixed);
    }

    let lower = trimmed.to_ascii_lowercase();

    // 后缀表来自 `SearchScope::SUFFIXED`（单一来源）；`@artist` 是同义别名。
    let suffixes = SearchScope::SUFFIXED
        .into_iter()
        .map(|scope| (scope.suffix(), scope))
        .chain([("@artist", SearchScope::Author)]);
    for (suffix, scope) in suffixes {
        if lower.ends_with(suffix) {
            let cut = trimmed.len().saturating_sub(suffix.len());
            let stripped = &trimmed[..cut];
            return (stripped.trim().to_string(), scope);
        }
    }

    (trimmed.to_string(), SearchScope::Mixed)
}

fn is_followed_author_query(keywords: &str, scope: SearchScope) -> bool {
    scope == SearchScope::Author && keywords.trim().is_empty()
}

struct FollowedAuthorPage {
    pub(super) items: Vec<SearchItem>,
    fetched_count: usize,
    pub(super) has_more: Option<bool>,
    total_count: Option<usize>,
}

fn parse_followed_author_page(response: &ApiResponse) -> FollowedAuthorPage {
    let items = response
        .body
        .get("data")
        .and_then(|value| value.as_array())
        .or_else(|| {
            response
                .body
                .get("artists")
                .and_then(|value| value.as_array())
        })
        .or_else(|| {
            response
                .body
                .pointer("/result/artists")
                .and_then(|value| value.as_array())
        });

    let fetched_count = items.map(|values| values.len()).unwrap_or_default();
    let parsed_items = items
        .map(|values| parse_author_items(values))
        .unwrap_or_default();

    let has_more = ["/hasMore", "/more", "/data/hasMore", "/result/hasMore"]
        .iter()
        .find_map(|pointer| {
            response
                .body
                .pointer(pointer)
                .and_then(|value| value.as_bool())
        });
    let total_count = ["/count", "/data/count", "/result/count"]
        .iter()
        .find_map(|pointer| parse_usize_value(response.body.pointer(pointer)));

    FollowedAuthorPage {
        items: parsed_items,
        fetched_count,
        has_more,
        total_count,
    }
}

fn followed_author_has_more(page: &FollowedAuthorPage, next_offset: usize) -> bool {
    if page.fetched_count == 0 {
        return false;
    }

    if let Some(has_more) = page.has_more {
        return has_more;
    }

    if let Some(total_count) = page.total_count {
        return next_offset < total_count;
    }

    page.fetched_count >= SEARCH_RESULT_PAGE_SIZE
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchRequest {
    First,
    /// advance 是已越过当前列表末尾、等下一页到达后再执行的移动量。
    More {
        offset: usize,
        advance: usize,
    },
}

#[derive(Debug)]
enum SearchError {
    Timeout,
    Network(anyhow::Error),
    Rejected(i64, Option<String>),
    Interrupted,
}

impl SearchError {
    fn message(&self, language: Language) -> String {
        match self {
            Self::Timeout => lang_text(language, "请求超时", "Request timed out").to_string(),
            Self::Network(error) => format!(
                "{}: {error}",
                lang_text(language, "网络请求失败", "Network request failed")
            ),
            Self::Rejected(code, message) => format!(
                "{}({code}): {}",
                lang_text(language, "请求失败", "Request failed"),
                message.as_deref().unwrap_or_else(|| lang_text(
                    language,
                    "未知错误",
                    "Unknown error"
                ))
            ),
            Self::Interrupted => lang_text(
                language,
                "搜索任务异常结束",
                "Search task ended unexpectedly",
            )
            .to_string(),
        }
    }
}

#[derive(Default)]
struct SearchPage {
    items: Vec<SearchItem>,
    next_offset: usize,
    has_more: bool,
    warnings: Vec<(SearchScope, SearchError)>,
}

// 搜索结果包含不可克隆的封面状态，只有搜索页一个消费者。句柄与单次结果通道
// 同属控制器；替换查询、离页或登出时丢弃句柄即取消任务，旧通道不会被复用。
struct PendingSearch {
    generation: u64,
    request: SearchRequest,
    rx: oneshot::Receiver<Result<SearchPage, SearchError>>,
    _task: JoinHandle<()>,
}

async fn search_response(
    timeout: Duration,
    request: impl Future<Output = anyhow::Result<ApiResponse>>,
) -> Result<ApiResponse, SearchError> {
    let response = compio::time::timeout(timeout, request)
        .await
        .map_err(|_| SearchError::Timeout)?
        .map_err(SearchError::Network)?;
    let code = response_code(&response);
    if code != 200 {
        return Err(SearchError::Rejected(
            code,
            first_non_empty(&response.body, &["/msg", "/message"]),
        ));
    }
    Ok(response)
}

fn parse_search_page(
    response: &ApiResponse,
    keywords: &str,
    scope: SearchScope,
    offset: usize,
) -> SearchPage {
    if is_followed_author_query(keywords, scope) {
        let page = parse_followed_author_page(response);
        // 接口的偏移按原始返回数推进，而非成功解析的作者数。
        let next_offset = offset.saturating_add(page.fetched_count);
        return SearchPage {
            has_more: followed_author_has_more(&page, next_offset),
            next_offset,
            items: page.items,
            ..SearchPage::default()
        };
    }
    let items = parse_search_items(response, scope);
    SearchPage {
        next_offset: offset.saturating_add(items.len()),
        has_more: items.len() >= SEARCH_RESULT_PAGE_SIZE,
        items,
        ..SearchPage::default()
    }
}

/// 辅助分区失败不影响单曲；游标只统计末尾的单曲分区。
fn merge_mixed_search(
    songs: Result<ApiResponse, SearchError>,
    artists: Result<ApiResponse, SearchError>,
    playlists: Result<ApiResponse, SearchError>,
) -> Result<SearchPage, SearchError> {
    let songs = songs?;
    let mut page = SearchPage::default();
    for (scope, result) in [
        (SearchScope::Author, artists),
        (SearchScope::Playlist, playlists),
    ] {
        match result {
            Ok(response) => page.items.extend(parse_search_items(&response, scope)),
            Err(error) => page.warnings.push((scope, error)),
        }
    }
    let songs = parse_search_items(&songs, SearchScope::Single);
    page.next_offset = songs.len();
    page.has_more = songs.len() >= SEARCH_RESULT_PAGE_SIZE;
    page.items.extend(songs);
    Ok(page)
}

async fn fetch_search_page(
    mut api: ApiState,
    keywords: String,
    scope: SearchScope,
    request: SearchRequest,
) -> Result<SearchPage, SearchError> {
    if scope == SearchScope::Mixed && request == SearchRequest::First {
        let mut artists_api = api.clone();
        let mut playlists_api = api.clone();
        // 各自限时；辅助请求超时不能让已成功的单曲请求也变成失败。
        let (songs, artists, playlists) = futures::join!(
            search_response(
                SEARCH_REQUEST_TIMEOUT,
                api.search(&keywords, 1, SEARCH_RESULT_PAGE_SIZE, 0),
            ),
            search_response(
                SEARCH_REQUEST_TIMEOUT,
                artists_api.search(&keywords, 100, MIXED_AUX_RESULT_LIMIT, 0),
            ),
            search_response(
                SEARCH_REQUEST_TIMEOUT,
                playlists_api.search(&keywords, 1000, MIXED_AUX_RESULT_LIMIT, 0),
            ),
        );
        return merge_mixed_search(songs, artists, playlists);
    }

    let offset = match request {
        SearchRequest::First => 0,
        SearchRequest::More { offset, .. } => offset,
    };
    let page_scope = match scope {
        SearchScope::Mixed => SearchScope::Single,
        other => other,
    };
    let response = search_response(SEARCH_REQUEST_TIMEOUT, async {
        if is_followed_author_query(&keywords, page_scope) {
            api.artist_sublist(SEARCH_RESULT_PAGE_SIZE, offset).await
        } else {
            api.search(
                &keywords,
                page_scope.search_type().unwrap_or(1),
                SEARCH_RESULT_PAGE_SIZE,
                offset,
            )
            .await
        }
    })
    .await?;
    Ok(parse_search_page(&response, &keywords, page_scope, offset))
}

/// 分区解析器：把 `result.<key>` 的数组转成条目。
type SearchSectionParser = fn(&[Value]) -> Vec<SearchItem>;

/// 按 scope 取对应分区并解析。`Mixed` 没有单一条目种类（由 `merge_mixed_search` 合并三段）。
fn parse_search_items(response: &ApiResponse, scope: SearchScope) -> Vec<SearchItem> {
    let Some(result) = response.body.get("result") else {
        return Vec::new();
    };

    let (key, parse): (&str, SearchSectionParser) = match scope {
        SearchScope::Mixed => return Vec::new(),
        SearchScope::Single => ("songs", parse_song_items),
        SearchScope::Album => ("albums", parse_album_items),
        SearchScope::Author => ("artists", parse_author_items),
        SearchScope::Playlist => ("playlists", parse_playlist_items),
    };

    result
        .get(key)
        .and_then(|value| value.as_array())
        .map(|items| parse(items))
        .unwrap_or_default()
}

fn parse_song_items(items: &[Value]) -> Vec<SearchItem> {
    let mut out = Vec::new();

    for item in items {
        let Some(name) = item.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        let artist = parse_artists(item).unwrap_or_else(|| "Unknown Artist".to_string());
        let duration = item
            .get("dt")
            .and_then(|value| value.as_i64())
            .or_else(|| item.get("duration").and_then(|value| value.as_i64()))
            .unwrap_or(0);

        out.push(SearchItem {
            kind: SearchItemKind::Song,
            left_label: format!("{} - {}", name, artist),
            right_label: format_duration(duration),
            song_id: parse_value_as_string(item.get("id")),
            album_id: None,
            playlist_id: None,
            artist_id: None,
            title: Some(name.to_string()),
            artist: Some(artist),
            album: item
                .pointer("/al/name")
                .and_then(|value| value.as_str())
                .map(|value| value.to_string()),
            cover_url: first_non_empty(item, &["/al/picUrl", "/album/picUrl"]),
            duration_ms: Some(duration),
            cover: CoverFetchState::default(),
        });
    }

    out
}

fn parse_album_items(items: &[Value]) -> Vec<SearchItem> {
    let mut out = Vec::new();

    for item in items {
        let Some(name) = item.get("name").and_then(|value| value.as_str()) else {
            continue;
        };

        let artist = item
            .pointer("/artist/name")
            .and_then(|value| value.as_str())
            .unwrap_or("Unknown Artist");
        let size = item
            .get("size")
            .and_then(|value| value.as_i64())
            .unwrap_or_default();

        out.push(SearchItem {
            kind: SearchItemKind::Album,
            left_label: format!("{} - {}", name, artist),
            right_label: format!("{} 首", size),
            song_id: None,
            album_id: parse_value_as_string(item.get("id")),
            playlist_id: None,
            artist_id: None,
            title: Some(name.to_string()),
            artist: Some(artist.to_string()),
            album: Some(name.to_string()),
            cover_url: first_non_empty(item, &["/picUrl", "/blurPicUrl"]),
            duration_ms: None,
            cover: CoverFetchState::default(),
        });
    }

    out
}

fn parse_author_items(items: &[Value]) -> Vec<SearchItem> {
    let mut out = Vec::new();

    for item in items {
        let Some(name) = item.get("name").and_then(|value| value.as_str()) else {
            continue;
        };

        let album_size = item
            .get("albumSize")
            .and_then(|value| value.as_i64())
            .unwrap_or_default();

        out.push(SearchItem {
            kind: SearchItemKind::Artist,
            left_label: name.to_string(),
            right_label: format!("{} 张专辑", album_size),
            song_id: None,
            album_id: None,
            playlist_id: None,
            artist_id: parse_value_as_string(item.get("id")),
            title: None,
            artist: Some(name.to_string()),
            album: None,
            cover_url: first_non_empty(item, &["/picUrl", "/img1v1Url", "/avatarUrl"]),
            duration_ms: None,
            cover: CoverFetchState::default(),
        });
    }

    out
}

fn parse_playlist_items(items: &[Value]) -> Vec<SearchItem> {
    let mut out = Vec::new();

    for item in items {
        let Some(name) = item.get("name").and_then(|value| value.as_str()) else {
            continue;
        };

        let creator = item
            .pointer("/creator/nickname")
            .and_then(|value| value.as_str())
            .unwrap_or("Unknown User");
        let count = item
            .get("trackCount")
            .and_then(|value| value.as_i64())
            .unwrap_or_default();

        out.push(SearchItem {
            kind: SearchItemKind::Playlist,
            left_label: format!("{} - {}", name, creator),
            right_label: format!("{} 首", count),
            song_id: None,
            album_id: None,
            playlist_id: parse_value_as_string(item.get("id")),
            artist_id: None,
            title: None,
            artist: None,
            album: None,
            cover_url: first_non_empty(item, &["/coverImgUrl", "/picUrl"]),
            duration_ms: None,
            cover: CoverFetchState::default(),
        });
    }

    out
}

impl App {
    pub(super) fn advance_search_focus(&mut self, steps: usize) {
        if let Some(request) = self.search.advance(steps) {
            self.dispatch_search_page(request);
        }
    }

    fn dispatch_search_page(&mut self, request: SearchRequest) {
        let (keywords, _) = parse_search_input(&self.search.query);
        let fetch = fetch_search_page(self.api.clone(), keywords, self.search.scope, request);
        self.search.start(request, self.wake.clone(), fetch);
    }

    pub(super) fn tick_search_fetch(&mut self) {
        let active = self.page == Page::Search && !self.should_quit;
        let Some((request, result)) = self.search.poll(active) else {
            return;
        };
        let language = self.config.language;
        let mut page = match result {
            Ok(page) => page,
            Err(error) => {
                // 首屏派发时已经清空旧结果；分页失败不改变列表、游标或重试资格。
                let action = match request {
                    SearchRequest::First => self.lang_text("搜索失败", "Search failed"),
                    SearchRequest::More { .. } => {
                        self.lang_text("加载更多失败", "Failed to load more results")
                    }
                };
                status::error(format!("{action}: {}", error.message(language)));
                return;
            }
        };
        for (scope, error) in &page.warnings {
            log::warn!(
                "{} {}: {}",
                scope.display_name(language),
                self.lang_text("分区搜索失败", "section search failed"),
                error.message(language)
            );
        }
        // 只有仍属于当前页面的结果才允许派发头像请求。
        self.load_search_item_covers(&mut page.items);
        let exhausted = page.items.is_empty() && !page.has_more;
        let next = self.search.apply_page(request, page);
        let scope = self.search.scope.display_name(language);
        let count = self.search.len();
        let message = match (language, request) {
            (Language::Zh, SearchRequest::First) => format!("{scope} 搜索完成，共 {count} 条"),
            (Language::En, SearchRequest::First) => {
                format!("{scope} search complete: {count} results")
            }
            (Language::Zh, _) if exhausted => format!("{scope} 搜索结果已全部加载，共 {count} 条"),
            (Language::En, _) if exhausted => format!("{scope}: all {count} results loaded"),
            (Language::Zh, _) => format!("{scope} 已加载 {count} 条"),
            (Language::En, _) => format!("{scope}: {count} results loaded"),
        };
        status::info(message);
        if let Some(next) = next {
            self.dispatch_search_page(next);
        }
    }

    /// 搜索页打开作者：立即落占位作者页 + 派发后台拉取（结果由 `tick_author_fetch` 搬进来）。
    fn open_focused_search_author(&mut self) {
        let (artist_id, title, fallback_cover_url) = {
            let Some(item) = self.search.results().get(self.search.focused_idx) else {
                return;
            };

            let Some(artist_id) = item.artist_id.clone() else {
                status::info(self.lang_text(
                    "当前结果缺少作者 ID，无法打开作者页",
                    "The current result has no author ID",
                ));
                return;
            };

            (artist_id, item.left_label.clone(), item.cover_url.clone())
        };

        self.browse.author = AuthorState::placeholder(
            title,
            self.lang_text("正在加载作者…", "Loading artist…")
                .to_string(),
        );
        self.playlist_section_return_snapshot = None;
        self.author_return_page = Page::Search;

        let fut = fetch_author_page_by_id(
            self.api.clone(),
            self.config.language,
            artist_id,
            fallback_cover_url,
        );
        let fut: AuthorFetchTask = Box::pin(async move { Some(fut.await) });
        self.browse.author_fetch = Some(spawn_shared(fut, self.wake.clone()));
        self.open_browse_page(Page::Author);
    }

    /// 搜索页打开专辑：立即落占位歌单页 + 派发后台拉取（结果由 `tick_playlist_fetch` 搬进来）。
    fn open_focused_search_album(&mut self) {
        let (album_id, title, fallback_cover_url) = {
            let Some(item) = self.search.results().get(self.search.focused_idx) else {
                return;
            };

            let Some(album_id) = item.album_id.clone() else {
                status::info(self.lang_text(
                    "当前结果缺少专辑 ID，无法打开专辑页",
                    "The current result has no album ID",
                ));
                return;
            };

            (
                album_id,
                item.title
                    .clone()
                    .unwrap_or_else(|| item.left_label.clone()),
                item.cover_url.clone(),
            )
        };

        self.browse.playlist.cancel_pagination();
        self.browse.playlist = PlaylistState::placeholder(
            title,
            self.lang_text("正在加载专辑…", "Loading album…")
                .to_string(),
        );
        self.playlist_section_return_snapshot = None;
        self.playlist_return_page = Page::Search;

        let fut = fetch_album_page(
            self.api.clone(),
            self.config.language,
            album_id,
            fallback_cover_url,
        );
        let fut: PlaylistFetchTask = Box::pin(async move { Some(fut.await) });
        self.downloads.page_kind = PlaylistPageKind::Album;
        self.browse.playlist_fetch = Some(PlaylistFetchSlot {
            kind: PlaylistPageKind::Album,
            future: spawn_shared(fut, self.wake.clone()),
        });
        self.open_browse_page(Page::Playlist);
    }

    /// 搜索页打开歌单：立即落占位歌单页 + 派发后台拉取（结果由 `tick_playlist_fetch` 搬进来）。
    fn open_focused_search_playlist(&mut self) {
        let (playlist_id, title, fallback_cover_url) = {
            let Some(item) = self.search.results().get(self.search.focused_idx) else {
                return;
            };

            let Some(playlist_id) = item.playlist_id.clone() else {
                status::info(self.lang_text(
                    "当前结果缺少歌单 ID，无法打开歌单页",
                    "The current result has no playlist ID",
                ));
                return;
            };

            (playlist_id, item.left_label.clone(), item.cover_url.clone())
        };

        self.browse.playlist.cancel_pagination();
        self.browse.playlist = PlaylistState::placeholder(
            title,
            self.lang_text("正在加载歌单…", "Loading playlist…")
                .to_string(),
        );
        self.playlist_section_return_snapshot = None;
        self.playlist_return_page = Page::Search;

        let fut = fetch_playlist_page(
            self.api.clone(),
            self.config.language,
            playlist_id,
            fallback_cover_url,
            self.browse.home_sidebar.liked_playlist_id.clone(),
            self.browse.home_sidebar.user_id.clone(),
        );
        let fut: PlaylistFetchTask = Box::pin(async move { Some(fut.await) });
        self.downloads.page_kind = PlaylistPageKind::Playlist;
        self.browse.playlist_fetch = Some(PlaylistFetchSlot {
            kind: PlaylistPageKind::Playlist,
            future: spawn_shared(fut, self.wake.clone()),
        });
        self.open_browse_page(Page::Playlist);
    }

    pub(super) async fn activate_focused_search_result(&mut self) {
        let Some(kind) = self
            .search
            .results()
            .get(self.search.focused_idx)
            .map(|item| item.kind)
        else {
            return;
        };

        match kind {
            SearchItemKind::Song => self.play_focused_search_track().await,
            SearchItemKind::Album => self.open_focused_search_album(),
            SearchItemKind::Artist => self.open_focused_search_author(),
            SearchItemKind::Playlist => self.open_focused_search_playlist(),
        }
    }

    pub(super) fn handle_search_box_key(&mut self, key: KeyEvent) {
        // 可输入的字符优先当作文本，即使搜索框键被重绑成单个字母也能正常打字。
        let typed_char = matches!(key.code, KeyCode::Char(_))
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT);
        if !typed_char && crate::data::keymap::keybind_matches(&self.config.keybind_search_box, key)
        {
            self.close_overlay();
            return;
        }

        match key.code {
            KeyCode::Esc => self.close_overlay(),
            KeyCode::Enter => self.execute_search_from_box(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left => self.input.move_cursor(-1),
            KeyCode::Right => self.input.move_cursor(1),
            KeyCode::Home => {
                self.input.search_box_cursor = 0;
            }
            KeyCode::End => {
                self.input.search_box_cursor = char_count(&self.input.search_box_input);
            }
            KeyCode::Char(ch)
                if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) =>
            {
                self.input.insert(ch);
            }
            _ => {}
        }

        self.input.search_box_cursor = self
            .input
            .search_box_cursor
            .min(char_count(&self.input.search_box_input));
    }

    pub(super) fn handle_search_box_click(&mut self, col: u16, row: u16) {
        let Ok((term_w, term_h)) = crossterm::terminal::size() else {
            return;
        };
        if term_w < 20 || term_h < 2 {
            return;
        }

        let visible_h = ((self.input.search_motion.value()
            * f32::from(crate::ui::search_box::TARGET_HEIGHT))
        .round() as u16)
            .min(term_h);
        if visible_h < crate::ui::search_box::TARGET_HEIGHT {
            return;
        }

        let width = (term_w / 2).max(24).min(term_w.saturating_sub(2));
        let area_x = term_w.saturating_sub(width) / 2;
        let area_y = 0_u16;
        let area = HitRect {
            x: area_x,
            y: area_y,
            width,
            height: visible_h,
        };

        if !area.contains(col, row) {
            return;
        }

        let inner_x = area.x.saturating_add(1);
        let inner_y = area.y.saturating_add(1);
        let inner_w = area.width.saturating_sub(2);
        if inner_w == 0 || row != inner_y {
            return;
        }

        if col <= inner_x {
            self.input.search_box_cursor = 0;
            return;
        }

        let max_col = inner_x.saturating_add(inner_w).saturating_sub(1);
        if col >= max_col {
            self.input.search_box_cursor = char_count(&self.input.search_box_input);
            return;
        }

        let rel = col.saturating_sub(inner_x);
        self.input.search_box_cursor =
            char_index_for_display_column(&self.input.search_box_input, rel);
    }

    pub(super) async fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Left => {
                self.search.pending = None;
                self.page = self.search_return_page;
            }
            KeyCode::Tab | KeyCode::Down => {
                self.advance_search_focus(1);
            }
            KeyCode::BackTab | KeyCode::Up => {
                let _ = self.search.focus_prev();
            }
            KeyCode::Enter => self.activate_focused_search_result().await,
            _ => {}
        }
    }

    pub(super) fn open_search_box(&mut self) {
        if self.page != Page::Search {
            self.search_return_page = Page::Home;
        }
        self.input.set_text(self.search.query.clone());
        self.input.search_motion.set(
            true,
            Instant::now(),
            SEARCH_BOX_ANIM_DURATION,
            Curve::EaseOut,
        );
        self.overlay = Some(Overlay::SearchBox);
    }

    fn execute_search_from_box(&mut self) {
        let raw_query = self.input.search_box_input.trim().to_string();
        let (keywords, scope) = parse_search_input(&raw_query);
        if keywords.is_empty() && !is_followed_author_query(&keywords, scope) {
            status::info(self.lang_text("请输入搜索关键词", "Please enter search keywords"));
            return;
        }

        if self.search.begin_query(raw_query, &keywords, scope) {
            self.search_item_hits.clear();
            self.search_item_download_hits.clear();
            self.last_content_click = None;
            let request = SearchRequest::First;
            let fetch = fetch_search_page(self.api.clone(), keywords, scope, request);
            self.search.start(request, self.wake.clone(), fetch);
        }
        self.playlist_section_return_snapshot = None;
        self.page = Page::Search;
        self.close_overlay();
    }

    /// 作者条目要渲染头像：结果落定时一次性发起封面请求（复用封面管线）。
    fn load_search_item_covers(&self, items: &mut [SearchItem]) {
        for item in items.iter_mut() {
            if item.kind != SearchItemKind::Artist || item.cover.url.is_some() {
                continue;
            }
            if let Some(url) = item.cover_url.clone() {
                item.cover.load(self.api.clone(), url);
            }
        }
    }
}

/// 搜索页控制器：持有结果、焦点、分页游标、在途请求和渲染布局索引。
pub(crate) struct SearchController {
    pub(super) query: String,
    pub(crate) focused_idx: usize,
    results: Vec<SearchItem>,
    pub(crate) scope: SearchScope,
    pub(super) next_offset: usize,
    pub(super) has_more: bool,
    scroll_rows: usize,
    view_rows: usize,
    card_mode: bool,
    compact_layout_index: Vec<usize>,
    card_layout_index: Vec<usize>,
    compact_total_rows: usize,
    card_total_rows: usize,
    item_ordinals: Vec<usize>,
    generation: u64,
    pending: Option<PendingSearch>,
}

impl Default for SearchController {
    fn default() -> Self {
        Self {
            query: String::new(),
            focused_idx: 0,
            results: Vec::new(),
            scope: SearchScope::Mixed,
            next_offset: 0,
            has_more: false,
            scroll_rows: 0,
            view_rows: 1,
            card_mode: false,
            compact_layout_index: Vec::new(),
            card_layout_index: Vec::new(),
            compact_total_rows: 0,
            card_total_rows: 0,
            item_ordinals: Vec::new(),
            generation: next_list_generation(),
            pending: None,
        }
    }
}

impl SearchController {
    fn begin_query(&mut self, query: String, keywords: &str, scope: SearchScope) -> bool {
        let duplicate = self.scope == scope
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request == SearchRequest::First)
            && (self.query == query || parse_search_input(&self.query).0 == keywords);
        self.query = query;
        if duplicate {
            return false;
        }
        self.scope = scope;
        self.set_results(Vec::new(), 0, false);
        true
    }

    fn start(
        &mut self,
        request: SearchRequest,
        wake: WakeSignal,
        fetch: impl Future<Output = Result<SearchPage, SearchError>> + 'static,
    ) {
        let (tx, rx) = oneshot::channel();
        let task = compio::runtime::spawn(async move {
            let result = fetch.await;
            if tx.send(result).is_ok() {
                wake.notify();
            }
        });
        self.pending = Some(PendingSearch {
            generation: self.generation,
            request,
            rx,
            _task: task,
        });
    }

    fn poll(&mut self, active: bool) -> Option<(SearchRequest, Result<SearchPage, SearchError>)> {
        let pending = self.pending.as_mut()?;
        if !active
            || pending.generation != self.generation
            || matches!(pending.request, SearchRequest::More { offset, .. } if offset != self.next_offset)
        {
            self.pending = None;
            return None;
        }
        let result = match pending.rx.try_recv() {
            Ok(result) => result?,
            Err(_) => Err(SearchError::Interrupted),
        };
        let request = pending.request;
        self.pending = None;
        Some((request, result))
    }

    /// 移到末行时预取；已经在末行时才把后续移动记到在途分页上。
    fn advance(&mut self, mut steps: usize) -> Option<SearchRequest> {
        if steps == 0 || self.is_empty() {
            return None;
        }
        while steps > 0 && self.focus_next() {
            steps -= 1;
        }
        if !self.has_more || self.focused_idx + 1 != self.len() {
            return None;
        }
        if let Some(pending) = &mut self.pending {
            if let SearchRequest::More { advance, .. } = &mut pending.request {
                *advance = advance.saturating_add(steps);
            }
            return None;
        }
        Some(SearchRequest::More {
            offset: self.next_offset,
            advance: steps,
        })
    }

    fn apply_page(&mut self, request: SearchRequest, page: SearchPage) -> Option<SearchRequest> {
        match request {
            SearchRequest::First => self.set_results(page.items, page.next_offset, page.has_more),
            SearchRequest::More { advance, .. } => {
                let added = self.append_results(page.items);
                self.next_offset = page.next_offset;
                self.has_more = page.has_more;
                if added > 0 && advance > 0 {
                    return self.advance(advance);
                }
            }
        }
        None
    }

    fn rebuild_layout_index(&mut self) {
        self.compact_layout_index.clear();
        self.card_layout_index.clear();
        self.item_ordinals.clear();
        self.compact_layout_index.reserve(self.results.len());
        self.card_layout_index.reserve(self.results.len());
        self.item_ordinals.reserve(self.results.len());

        let mut compact_row = 0usize;
        let mut card_row = 0usize;
        let mut counts = [0usize; 4];
        for index in 0..self.results.len() {
            let kind = self.results[index].kind;
            let divider = usize::from(index > 0 && self.results[index - 1].kind != kind);
            self.compact_layout_index.push(compact_row);
            self.card_layout_index.push(card_row);
            let count = match kind {
                SearchItemKind::Song => &mut counts[0],
                SearchItemKind::Album => &mut counts[1],
                SearchItemKind::Artist => &mut counts[2],
                SearchItemKind::Playlist => &mut counts[3],
            };
            *count += 1;
            self.item_ordinals.push(*count);
            compact_row = compact_row.saturating_add(divider + kind.rows(false));
            card_row = card_row.saturating_add(divider + kind.rows(true));
        }
        self.compact_total_rows = compact_row;
        self.card_total_rows = card_row;
    }

    fn layout_index(&self) -> &[usize] {
        if self.card_mode {
            &self.card_layout_index
        } else {
            &self.compact_layout_index
        }
    }

    fn row_span(&self, index: usize) -> usize {
        let kind = self.results[index].kind;
        let divider = usize::from(index > 0 && self.results[index - 1].kind != kind);
        divider + kind.rows(self.card_mode)
    }

    pub(crate) fn item_start_row(&self, index: usize) -> usize {
        self.layout_index()
            .get(index)
            .copied()
            .unwrap_or(self.total_rows())
    }

    pub(crate) fn item_end_row(&self, index: usize) -> usize {
        self.item_start_row(index) + self.row_span(index)
    }

    pub(crate) fn item_ordinal(&self, index: usize) -> usize {
        self.item_ordinals.get(index).copied().unwrap_or(1)
    }

    pub(crate) fn divider_rows(&self, index: usize) -> usize {
        usize::from(index > 0 && self.results[index - 1].kind != self.results[index].kind)
    }

    fn total_rows(&self) -> usize {
        if self.card_mode {
            self.card_total_rows
        } else {
            self.compact_total_rows
        }
    }

    fn max_scroll_rows(&self) -> usize {
        self.total_rows().saturating_sub(self.view_rows.max(1))
    }

    fn clamp_scroll(&mut self) {
        self.scroll_rows = self.scroll_rows.min(self.max_scroll_rows());
    }

    fn ensure_focus_visible(&mut self) {
        if self.results.is_empty() {
            self.focused_idx = 0;
            self.scroll_rows = 0;
            return;
        }
        self.focused_idx = self.focused_idx.min(self.results.len() - 1);
        let view = self.view_rows.max(1);
        let start = self.item_start_row(self.focused_idx);
        let end = self.item_end_row(self.focused_idx);
        if end > self.scroll_rows.saturating_add(view) {
            self.scroll_rows = end - view;
        }
        if start < self.scroll_rows {
            self.scroll_rows = start;
        }
        self.clamp_scroll();
    }

    pub(crate) fn set_viewport(&mut self, view_rows: usize, card_mode: bool) {
        self.view_rows = view_rows.max(1);
        self.card_mode = card_mode;
        if self.compact_layout_index.len() != self.results.len()
            || self.card_layout_index.len() != self.results.len()
        {
            self.rebuild_layout_index();
        }
        self.ensure_focus_visible();
    }

    pub(crate) fn effective_scroll_rows(&self) -> usize {
        self.scroll_rows.min(self.max_scroll_rows())
    }

    /// Returns only entries intersecting the row viewport, using cached starts.
    pub(crate) fn visible_range(&self, top: usize, bottom: usize) -> Range<usize> {
        let starts = self.layout_index();
        let mut first = 0usize;
        let mut high = starts.len();
        while first < high {
            let mid = first + (high - first) / 2;
            if self.item_end_row(mid) <= top {
                first = mid + 1;
            } else {
                high = mid;
            }
        }
        let mut last = first;
        high = starts.len();
        while last < high {
            let mid = last + (high - last) / 2;
            if starts[mid] < bottom {
                last = mid + 1;
            } else {
                high = mid;
            }
        }
        first..last
    }

    pub(super) fn page_items(&self) -> usize {
        let top = self.effective_scroll_rows();
        let bottom = top.saturating_add(self.view_rows.max(1));
        self.visible_range(top, bottom).len().max(1)
    }

    pub(super) fn set_focus(&mut self, index: usize) {
        // 用户已重新选择焦点：保留预取，但不可再执行此前越界的向下移动。
        if let Some(PendingSearch {
            request: SearchRequest::More { advance, .. },
            ..
        }) = &mut self.pending
        {
            *advance = 0;
        }
        if self.results.is_empty() {
            self.focused_idx = 0;
            self.scroll_rows = 0;
            return;
        }
        self.focused_idx = index.min(self.results.len() - 1);
        self.ensure_focus_visible();
    }

    pub(super) fn focus_next(&mut self) -> bool {
        if self.results.is_empty() || self.focused_idx + 1 >= self.results.len() {
            return false;
        }
        self.focused_idx += 1;
        self.ensure_focus_visible();
        true
    }

    pub(super) fn focus_prev(&mut self) -> bool {
        let moved = self.focused_idx > 0;
        self.set_focus(self.focused_idx.saturating_sub(1));
        moved
    }

    pub(crate) fn set_results(
        &mut self,
        results: Vec<SearchItem>,
        next_offset: usize,
        has_more: bool,
    ) {
        self.pending = None;
        self.results = results;
        self.focused_idx = 0;
        self.next_offset = next_offset;
        self.has_more = has_more;
        self.scroll_rows = 0;
        self.rebuild_layout_index();
        self.generation = next_list_generation();
        self.ensure_focus_visible();
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    fn append_results(&mut self, mut results: Vec<SearchItem>) -> usize {
        let added = results.len();
        self.results.append(&mut results);
        self.rebuild_layout_index();
        self.generation = next_list_generation();
        self.clamp_scroll();
        added
    }
    pub(crate) fn results(&self) -> &[SearchItem] {
        &self.results
    }

    pub(crate) fn cover_mut(&mut self, index: usize) -> &mut super::cover_state::CoverFetchState {
        &mut self.results[index].cover
    }

    pub(crate) fn len(&self) -> usize {
        self.results.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.results.is_empty()
    }
}

#[cfg(test)]
mod tests;
