use crate::app::{App, Overlay, Page};
use ratatui::Frame;
use ratatui::layout::Rect;

pub mod author;
pub mod home;
pub mod loading;
pub mod login;
pub mod lyric_view;
pub mod page_lyrics;
pub mod player_bar;
pub mod playlist;
pub mod search;
pub mod search_box;
pub mod settings;
pub mod small_window;
pub mod theme;

pub fn draw_settings(frame: &mut Frame, app: &mut App) -> Option<ratatui::layout::Position> {
    if app.is_small_window_context() {
        return None;
    }
    if matches!(
        app.overlay,
        Some(Overlay::Settings)
            | Some(Overlay::SettingsGeneral)
            | Some(Overlay::SettingsPlayback)
            | Some(Overlay::SettingsKeybinds)
            | Some(Overlay::SettingsLyrics)
            | Some(Overlay::SettingsDownload)
            | Some(Overlay::SettingsAbout)
    ) {
        settings::draw_settings_modal(frame, app);
    }
    if matches!(app.overlay, Some(Overlay::SearchBox)) {
        return search_box::draw_search_box_overlay(frame, app);
    }
    None
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    if let Some(content) = draw_page(frame, app) {
        app.render_page_transition(frame, content);
        // These surfaces belong to the host, not to the sliding browse page.
        if app.config.page_lyrics {
            page_lyrics::draw_page_lyrics_overlay(frame, app, content);
        }
        let area = frame.area();
        let player = Rect::new(
            area.x,
            content.bottom(),
            area.width,
            area.bottom().saturating_sub(content.bottom()),
        );
        player_bar::draw_collapsed_player_bar(frame, app, player);
    }
}

/// Untranslated page layout, also used by on-demand transition snapshots.
pub(crate) fn draw_page(frame: &mut Frame, app: &mut App) -> Option<Rect> {
    app.covers.begin_frame(&app.config);
    let size = frame.area();
    app.set_terminal_size(size.width, size.height);

    if app.config.small_window_display
        && !matches!(app.page, Page::Login | Page::Loading)
        && (size.width < crate::app::presentation::SMALL_WINDOW_MIN_WIDTH
            || size.height < crate::app::presentation::SMALL_WINDOW_MIN_HEIGHT)
    {
        match app.small_window_mode {
            Some(crate::app::presentation::SmallWindowMode::Flat) => {
                small_window::draw_flat(frame, app)
            }
            Some(crate::app::presentation::SmallWindowMode::Narrow) => {
                small_window::draw_narrow(frame, app)
            }
            None => draw_small_too_small(frame, app, size),
        }
        return None;
    }

    match app.page {
        Page::Login => {
            login::draw_login(frame, app);
            None
        }
        Page::Loading => {
            loading::draw_loading(frame, app);
            None
        }
        Page::Home => home::draw_home(frame, app),
        Page::Playlist => playlist::draw_playlist(frame, app),
        Page::Author => author::draw_author(frame, app),
        Page::Search => search::draw_search(frame, app),
    }
}

fn draw_small_too_small(frame: &mut Frame, app: &App, area: ratatui::layout::Rect) {
    use ratatui::layout::Alignment;
    use ratatui::widgets::{Block, Paragraph};

    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(
        Block::default().style(if app.config.transparent_background {
            ratatui::style::Style::default()
        } else {
            ratatui::style::Style::default().bg(app.theme.color_base())
        }),
        area,
    );
    frame.render_widget(
        Paragraph::new(match app.config.language {
            crate::data::config::Language::Zh => "终端窗口过小",
            crate::data::config::Language::En => "Terminal too small",
        })
        .style(ratatui::style::Style::default().fg(app.theme.color_subtext()))
        .alignment(Alignment::Center),
        area,
    );
}
