//! Shared settings rows. The callers keep their own modal geometry and hit storage.

use super::{
    MEDIA_NAME_LABEL, adjust_path_window, audio_quality_label, caret_display_col,
    clip_to_display_width, download_quality_label, draw_theme_preview, modal_block, path_window,
    scroll_for_focus,
};
use crate::app::settings_controller::{
    SETTINGS_DOWNLOAD_ITEMS, SETTINGS_GENERAL_ROWS, SettingsTextEdit, lyrics_settings_row_enabled,
};
use crate::data::config::{BarChannels, BarNumber, Config, Language, VisualizeMode};
use crate::data::keymap::{self, KeyRow, KeyView};
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Paragraph, Wrap};

pub(crate) struct SettingsPanel<'a> {
    pub(crate) area: Rect,
    pub(crate) theme: &'a Theme,
    pub(crate) config: &'a Config,
    pub(crate) language: Language,
    pub(crate) vip: bool,
    pub(crate) fullscreen: bool,
}

/// The same visible slice drives painting and mouse registration. The pinned
/// about link has its own rectangle and keeps its index even on short screens.
pub(crate) struct VisibleRows {
    body: Rect,
    scroll: usize,
    about: Option<(usize, Rect)>,
}

impl VisibleRows {
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        (0..self.body.height)
            .map(move |offset| {
                let row = Rect::new(self.body.x, self.body.y + offset, self.body.width, 1);
                (self.scroll + usize::from(offset), row)
            })
            .chain(self.about)
    }
}

enum Row<'a> {
    Action(&'static str),
    Warning(&'static str),
    Theme(&'static str, &'a str),
    Value(&'static str, &'static str),
    Disabled(&'static str, &'static str),
    Input {
        label: &'static str,
        value: &'a str,
        edit: Option<&'a mut SettingsTextEdit>,
        min_width: usize,
    },
}

impl SettingsPanel<'_> {
    fn text(&self, zh: &'static str, en: &'static str) -> &'static str {
        match self.language {
            Language::Zh => zh,
            Language::En => en,
        }
    }

    fn on_off(&self, enabled: bool) -> &'static str {
        if enabled {
            self.text("开", "On")
        } else {
            self.text("关", "Off")
        }
    }

    fn toggle(&self, zh: &'static str, en: &'static str, enabled: bool) -> Row<'static> {
        Row::Value(self.text(zh, en), self.on_off(enabled))
    }

    fn layout(&self, frame: &mut Frame, title: &'static str, footer: u16) -> (Rect, Rect) {
        modal_block(frame, self.area, self.theme, title);
        let inner = self.area.inner(Margin {
            horizontal: 2,
            vertical: 1,
        });
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(footer),
            ])
            .split(inner);
        (rows[1], rows[2])
    }

    pub(crate) fn root(&self, frame: &mut Frame, selected: usize) -> VisibleRows {
        let (body, mut footer) = self.layout(frame, self.text(" 设置 ", " Settings "), 1);
        let mut items = [
            Row::Theme(self.text("主题", "Theme"), &self.config.theme),
            self.toggle(
                "背景透明",
                "Transparent Background",
                self.config.transparent_background,
            ),
            Row::Action(self.text("通用设置...", "General Settings...")),
            Row::Action(self.text("播放设置...", "Playback Settings...")),
            Row::Action(self.text("按键绑定...", "Keybinds...")),
            Row::Action(self.text("歌词设置...", "Lyrics Settings...")),
            Row::Action(self.text("下载设置...", "Download Settings...")),
            Row::Action(self.text("退出登录", "Logout")),
        ];
        let mut hits = self.draw_rows(frame, body, selected, &mut items, 0);
        if self.fullscreen {
            footer = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                .split(footer)[0];
        }
        if !footer.is_empty() {
            let index = items.len();
            let style = self.style(index == selected);
            frame.render_widget(Span::styled("  about", style), footer);
            hits.about = Some((index, footer));
        }
        hits
    }

    pub(crate) fn general(
        &self,
        frame: &mut Frame,
        selected: usize,
        scroll: &mut usize,
        edit: Option<&mut SettingsTextEdit>,
    ) -> VisibleRows {
        let (body, _) = self.layout(frame, self.text(" 通用设置 ", " General Settings "), 1);
        let cfg = self.config;
        let [zh, en] = MEDIA_NAME_LABEL;
        let mut items = [
            Row::Value(self.text("语言", "Language"), self.text("中文", "English")),
            Row::Value(
                self.text("图像协议", "Image Protocol"),
                cfg.cover_protocol().display_name(),
            ),
            self.toggle("显示提示", "Show Hints", cfg.show_hints),
            self.toggle(
                "小窗口显示",
                "Small Window Display",
                cfg.small_window_display,
            ),
            self.toggle(
                "主页更多推荐",
                "More Home Recommendations",
                cfg.home_more_recommend,
            ),
            self.toggle("听歌上报", "Scrobble to NetEase", cfg.scrobble),
            Row::Input {
                label: self.text(zh, en),
                value: if cfg.mpris_name.trim().is_empty() {
                    "CNMPlayer"
                } else {
                    &cfg.mpris_name
                },
                edit,
                min_width: usize::from(!self.fullscreen),
            },
        ];
        // Windows and macOS omit the MPRIS editor entirely, including its hit.
        let items = &mut items[..SETTINGS_GENERAL_ROWS];
        *scroll = scroll_for_focus(*scroll, items.len(), usize::from(body.height), selected);
        self.draw_rows(frame, body, selected, items, *scroll)
    }

    pub(crate) fn playback(&self, frame: &mut Frame, selected: usize) -> VisibleRows {
        let (body, _) = self.layout(frame, self.text(" 播放设置 ", " Playback Settings "), 1);
        let cfg = self.config;
        let mode = match cfg.visualize {
            VisualizeMode::Lyrics => self.text("仅歌词", "Lyrics"),
            VisualizeMode::Hidden => self.text("关闭", "Off"),
            VisualizeMode::Bars => self.text("频谱", "Bars"),
            VisualizeMode::Oscilloscope => self.text("示波器", "Oscilloscope"),
            VisualizeMode::Vector => self.text("矢量", "Vector"),
        };
        let count = match cfg.bar_number {
            BarNumber::Auto => self.text("自动", "Auto"),
            BarNumber::N16 => "16",
            BarNumber::N32 => "32",
            BarNumber::N48 => "48",
            BarNumber::N64 => "64",
            BarNumber::N80 => "80",
            BarNumber::N96 => "96",
        };
        let channels = match cfg.bar_channels {
            BarChannels::Mono => "Mono",
            BarChannels::Stereo => "Stereo",
        };
        let mut items = [
            Row::Value(self.text("可视化", "Visualization"), mode),
            self.toggle("频谱间隔", "Bars Gap", cfg.bars_gap),
            Row::Value(self.text("频谱数", "Bars Count"), count),
            Row::Value(self.text("声道", "Channels"), channels),
            self.toggle("封面边框", "Cover Border", cfg.album_border),
            Row::Value(
                self.text("音质", "Audio Quality"),
                audio_quality_label(self.language, cfg.playback_quality(self.vip)),
            ),
            self.toggle("播放记忆", "Playback Memory", cfg.playback_memory),
        ];
        self.draw_rows(frame, body, selected, &mut items, 0)
    }

    pub(crate) fn lyrics(&self, frame: &mut Frame, selected: usize) -> VisibleRows {
        let (body, _) = self.layout(frame, self.text(" 歌词 ", " Lyrics "), 1);
        let cfg = self.config;
        let snap = self.text("歌词浮窗边缘吸附", "Lyrics Overlay Edge Snap");
        let value = self.on_off(cfg.page_lyrics_snap);
        let mut items = [
            self.toggle("歌词浮窗", "Lyrics Overlay", cfg.page_lyrics),
            self.toggle("歌词浮窗拖动", "Lyrics Overlay Drag", cfg.page_lyrics_drag),
            if lyrics_settings_row_enabled(2, cfg.page_lyrics_drag) {
                Row::Value(snap, value)
            } else {
                Row::Disabled(snap, value)
            },
            self.toggle("逐字歌词", "Word-by-word Lyrics", cfg.word_lyrics),
            self.toggle("歌词翻译", "Lyrics Translation", cfg.lyric_translation),
        ];
        self.draw_rows(frame, body, selected, &mut items, 0)
    }

    pub(crate) fn download(
        &self,
        frame: &mut Frame,
        selected: usize,
        enabled: bool,
        path: &str,
        edit: Option<&mut SettingsTextEdit>,
        reset_armed: bool,
    ) -> VisibleRows {
        let (body, _) = self.layout(frame, self.text(" 下载设置 ", " Download Settings "), 1);
        let label = self.text("音质", "Audio Quality");
        let quality =
            download_quality_label(self.language, self.config.download_audio_quality, self.vip);
        let mut items: [Row; SETTINGS_DOWNLOAD_ITEMS] = [
            if enabled {
                Row::Value(label, quality)
            } else {
                Row::Disabled(label, quality)
            },
            Row::Input {
                label: self.text("下载路径", "Download Path"),
                value: path,
                edit,
                min_width: 1,
            },
            if reset_armed {
                Row::Warning(self.text("确认恢复", "Confirm Restore"))
            } else {
                Row::Action(self.text("恢复默认", "Restore Defaults"))
            },
        ];
        self.draw_rows(frame, body, selected, &mut items, 0)
    }

    pub(crate) fn keybinds(
        &self,
        frame: &mut Frame,
        selected: usize,
        scroll: &mut usize,
        rebinding: Option<usize>,
    ) -> impl Iterator<Item = (usize, Rect)> + use<> {
        let (view, footer_height) = if self.fullscreen {
            (KeyView::Fullscreen, 1)
        } else {
            (KeyView::Host, 2)
        };
        let (body, footer) =
            self.layout(frame, self.text(" 按键绑定 ", " Keybinds "), footer_height);
        let rows = keymap::key_rows(view);
        let visible = usize::from(body.height);
        *scroll = keymap::scroll_for_row(*scroll, rows, visible, selected);
        let positions = super::scrolled_rows(rows.len(), visible, *scroll)
            .map(move |(idx, offset)| (idx, Rect::new(body.x, body.y + offset, body.width, 1)));
        for (idx, mut rect) in positions.clone() {
            let row = rows[idx];
            let mut text = keymap::row_text(row, self.config, self.language, view);
            let style = match row {
                KeyRow::Header(_) => Style::default()
                    .fg(self.theme.color_accent3())
                    .add_modifier(Modifier::BOLD),
                KeyRow::Slot(slot) if rebinding == Some(slot) => {
                    text.push_str(self.text("  [等待输入]", "  [Waiting Input]"));
                    Style::default()
                        .fg(self.theme.color_accent())
                        .add_modifier(Modifier::BOLD)
                }
                KeyRow::Fixed(_) if idx != selected => {
                    Style::default().fg(self.theme.color_subtext())
                }
                _ => self.style(idx == selected),
            };
            if !row.is_header() {
                write_part(frame, &mut rect, "  ", style);
            }
            frame.render_widget(Span::styled(text, style), rect);
        }
        let editing;
        let hint = if self.fullscreen {
            self.text(
                "Up/Down 浏览  Ctrl+K 关闭  Esc 返回（仅查看）",
                "Up/Down browse  Ctrl+K close  Esc back (view only)",
            )
        } else if let Some(index) = rebinding {
            editing = format!(
                "{}: {}  {}",
                self.text("正在重绑", "Rebinding"),
                keymap::row_text(KeyRow::Slot(index), self.config, self.language, view),
                self.text(
                    "按下新快捷键，Esc 取消",
                    "Press a new shortcut, Esc to cancel"
                )
            );
            editing.as_str()
        } else {
            let [zh, en] = super::KEYBIND_PAGE_HINT;
            self.text(zh, en)
        };
        let hint = Paragraph::new(hint).style(super::base_bg_style(self.theme));
        frame.render_widget(
            if self.fullscreen {
                hint
            } else {
                hint.wrap(Wrap { trim: true })
            },
            footer,
        );
        positions.filter(move |&(index, _)| !rows[index].is_header())
    }

    fn style(&self, selected: bool) -> Style {
        if selected {
            Style::default()
                .fg(self.theme.color_accent2())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.color_text())
        }
    }

    fn draw_rows(
        &self,
        frame: &mut Frame,
        mut body: Rect,
        selected: usize,
        items: &mut [Row<'_>],
        scroll: usize,
    ) -> VisibleRows {
        body.height = body.height.min((items.len() - scroll) as u16);
        let visible = VisibleRows {
            body,
            scroll,
            about: None,
        };
        for (index, rect) in visible.iter() {
            let item = &mut items[index];
            let style = match item {
                Row::Disabled(..) => Style::default().fg(self.theme.color_subtext()),
                Row::Warning(_) => Style::default()
                    .fg(self.theme.color_accent3())
                    .add_modifier(Modifier::BOLD),
                _ => self.style(index == selected),
            };
            let mut rest = rect;
            write_part(frame, &mut rest, "  ", style);
            match item {
                Row::Action(text) | Row::Warning(text) => {
                    frame.render_widget(Span::styled(*text, style), rest);
                }
                Row::Theme(label, name) => {
                    write_part(frame, &mut rest, label, style);
                    write_part(frame, &mut rest, ":   ", style);
                    frame.render_widget(Span::styled(*name, style), rest);
                    draw_theme_preview(frame, self.theme, rect, label);
                }
                Row::Value(label, value) | Row::Disabled(label, value) => {
                    write_part(frame, &mut rest, label, style);
                    write_part(frame, &mut rest, ": ", style);
                    frame.render_widget(Span::styled(*value, style), rest);
                }
                Row::Input {
                    label,
                    value,
                    edit,
                    min_width,
                } => {
                    write_part(frame, &mut rest, label, style);
                    write_part(frame, &mut rest, ": ", style);
                    let width = usize::from(rest.width).max(*min_width);
                    if let Some(edit) = edit {
                        self.draw_edit(frame, rest, edit, width);
                    } else {
                        let clipped = clip_to_display_width(value, width);
                        frame.render_widget(Span::styled(clipped, style), rest);
                    }
                }
            }
        }
        visible
    }

    fn draw_edit(
        &self,
        frame: &mut Frame,
        mut area: Rect,
        edit: &mut SettingsTextEdit,
        width: usize,
    ) {
        let col = caret_display_col(&edit.buffer, edit.cursor);
        edit.window_col = adjust_path_window(edit.window_col, col, width);
        let (window, caret) = path_window(&edit.buffer, edit.cursor, width, edit.window_col);
        let style = Style::default()
            .fg(self.theme.color_text())
            .bg(self.theme.color_buff());
        let (head, cursor, tail) = match window.char_indices().nth(caret) {
            Some((pos, ch)) => {
                let end = pos + ch.len_utf8();
                (&window[..pos], &window[pos..end], &window[end..])
            }
            None => (window.as_ref(), " ", ""),
        };
        write_part(frame, &mut area, head, style);
        write_part(
            frame,
            &mut area,
            cursor,
            style.add_modifier(Modifier::REVERSED),
        );
        frame.render_widget(Span::styled(tail, style), area);
    }
}

/// Use the renderer's end column: whole-string widths can combine separate cells.
fn write_part(frame: &mut Frame, area: &mut Rect, text: &str, style: Style) {
    *area = area.intersection(frame.area());
    if area.is_empty() {
        return;
    }
    let (end, _) =
        frame
            .buffer_mut()
            .set_stringn(area.x, area.y, text, usize::from(area.width), style);
    area.width -= end - area.x;
    area.x = end;
}
