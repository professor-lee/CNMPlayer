pub(crate) mod panel;

use self::panel::SettingsPanel;
use super::theme::{ColorCapability, Theme};
use crate::app::{App, Overlay};
use crate::data::config::{AudioQuality, DownloadQuality, Language};
use crate::tmplayer::data::about::{BrailleImage, about_info, about_version_line};
use crate::tmplayer::ui::borders::SOLID_BORDER;
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

pub fn draw_settings_modal(frame: &mut Frame, app: &mut App) {
    let size = frame.area();
    app.clear_settings_item_hits();
    if matches!(app.overlay, Some(Overlay::SettingsAbout)) {
        draw_about_modal(frame, app, size);
        return;
    }

    let area = centered_rect(70, 20, size);
    let panel = SettingsPanel {
        area,
        config: &app.config,
        theme: &app.theme,
        language: app.config.language,
        vip: app.vip_audio_unlocked,
        fullscreen: false,
    };
    let rows = match app.overlay {
        Some(Overlay::SettingsGeneral) => panel.general(
            frame,
            app.settings.general_selected,
            &mut app.settings.general_scroll,
            app.settings.mpris_name_edit.as_mut(),
        ),
        Some(Overlay::SettingsPlayback) => panel.playback(frame, app.settings.playback_selected),
        Some(Overlay::SettingsLyrics) => panel.lyrics(frame, app.settings.lyrics_selected),
        Some(Overlay::SettingsDownload) => {
            let path = app
                .settings
                .download_path_edit
                .is_none()
                .then(|| app.download_display_path());
            panel.download(
                frame,
                app.settings.download_selected,
                app.download_settings_enabled(),
                path.as_deref().unwrap_or_default(),
                app.settings.download_path_edit.as_mut(),
                app.settings.download_reset_armed,
            )
        }
        Some(Overlay::SettingsKeybinds) => {
            let rows = panel.keybinds(
                frame,
                app.settings.keybind_selected,
                &mut app.settings.keybind_scroll,
                app.settings.keybind_rebinding,
            );
            for (index, rect) in rows {
                app.push_settings_item_hit(rect.into(), index);
            }
            return;
        }
        _ => panel.root(frame, app.settings.selected),
    };
    for (index, rect) in rows.iter() {
        app.push_settings_item_hit(rect.into(), index);
    }
}

fn modal_block(frame: &mut Frame, area: Rect, theme: &Theme, title: &'static str) {
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_set(SOLID_BORDER)
            .title(title)
            .style(base_bg_style(theme)),
        area,
    );
}

/// 在主题标签后、名称前显示两列 2×2 色板，保留原有缩进和鼠标命中区。
fn draw_theme_preview(frame: &mut Frame, theme: &Theme, row: Rect, label: &str) {
    if row.is_empty() || theme.capability == ColorCapability::NoColor {
        return;
    }
    // 两列缩进 + 标签的终端列宽 + ": "；中英文均按显示列定位。
    let prefix_width = (display_width(label) + 4) as u16;
    if row.width <= prefix_width {
        return;
    }

    let bottom = theme.color_accent3();
    for (offset, top) in [theme.color_accent(), theme.color_accent2()]
        .into_iter()
        .take(usize::from(row.width - prefix_width))
        .enumerate()
    {
        if let Some(cell) = frame
            .buffer_mut()
            .cell_mut((row.x + prefix_width + offset as u16, row.y))
        {
            cell.set_symbol("▀")
                .set_style(Style::reset().fg(top).bg(bottom));
        }
    }
}

/// 通用设置末行（MPRIS 服务名称输入框）的中英文标签，对应 MPRIS 的 Identity。
/// 只有 Linux 显示该行，见 `SETTINGS_GENERAL_ROWS`。
pub(crate) const MEDIA_NAME_LABEL: [&str; 2] = ["MPRIS服务名称", "MPRIS Service Name"];

/// 按键绑定页底部提示 `[中文, 英文]`；macOS 的恢复默认键不同，见 `macos/keybinds.rs`。
#[cfg(not(target_os = "macos"))]
const KEYBIND_PAGE_HINT: [&str; 2] = [
    "Enter 重绑  Ctrl+Alt+R 重置  Ctrl+K 关闭  Esc 返回",
    "Enter rebind  Ctrl+Alt+R reset  Ctrl+K close  Esc back",
];
#[cfg(target_os = "macos")]
use crate::mac::keybinds::KEYBIND_PAGE_HINT;

// Match Buffer::set_stringn: a grapheme is either fully visible or omitted.
fn edit_width(glyph: &str) -> usize {
    if glyph.chars().any(char::is_control) {
        return 0;
    }
    usize::from(glyph.cell_width())
}

/// 编辑器使用字符下标；落在组合字素内的光标反显整个字素。
pub(crate) fn caret_display_col(text: &str, mut cursor: usize) -> usize {
    let mut col = 0;
    for glyph in text.graphemes(true) {
        let Some(remaining) = cursor.checked_sub(glyph.chars().count()) else {
            break;
        };
        col += edit_width(glyph);
        cursor = remaining;
    }
    col
}

/// 编辑态窗口的左边界：**只在光标撞到边界时**挪动，且**一次只挪一个字符**。
///
/// 光标在窗口内 → 不动（文本不跟着每一次光标移动一起滑）；
/// 撞右边界 → 窗口右移一格、光标贴回右端；撞左边界 → 窗口左移一格；
/// 一次性跳很远（Home / End / 点击）时直接对齐，保证光标落在窗口内。
pub(crate) fn adjust_path_window(window: usize, caret_col: usize, width: usize) -> usize {
    if width == 0 {
        return 0;
    }

    if caret_col < window {
        caret_col
    } else if caret_col >= window + width {
        (caret_col + 1).saturating_sub(width)
    } else {
        window
    }
}

/// 返回窗口串与光标在窗口内的字素下标。`start_col` 是窗口左边界的显示列。
pub(crate) fn path_window(
    text: &str,
    cursor: usize,
    width: usize,
    start_col: usize,
) -> (Cow<'_, str>, usize) {
    if width == 0 {
        return (Cow::Borrowed(""), 0);
    }

    let mut start = 0;
    let mut end = text.len();
    let mut col = 0;
    let mut padding = 0;
    let mut index = 0;
    let mut visible_glyphs = 0;
    let mut caret = None;
    for (pos, glyph) in text.grapheme_indices(true) {
        let next = col + edit_width(glyph);
        let next_index = index + glyph.chars().count();
        if next <= start_col || col < start_col {
            start = pos + glyph.len();
            // Only a wide glyph cut by the left edge needs replacement spaces.
            padding = next.saturating_sub(start_col).min(width);
            visible_glyphs = padding;
        } else {
            if (index..next_index).contains(&cursor) {
                caret = Some(visible_glyphs);
            }
            if next - start_col > width {
                end = pos;
                break;
            }
            visible_glyphs += 1;
        }
        index = next_index;
        col = next;
    }
    let caret = caret.unwrap_or(if cursor >= index { visible_glyphs } else { 0 });
    let visible = &text[start..end];
    let window = if padding == 0 {
        Cow::Borrowed(visible)
    } else {
        Cow::Owned(format!("{:padding$}{visible}", ""))
    };
    (window, caret)
}

pub(crate) fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// 与应用内列表一致的聚焦滚动：`scroll` 是当前偏移，**只在焦点行越过可视
/// 窗口的上/下边界时**才挪到刚好把它露出来的位置，其余情况视口不动
/// （渲染与命中区共用同一算法；主应用按键绑定页与全屏页按键提示弹窗共用）。
pub(crate) fn scroll_for_focus(
    scroll: usize,
    total: usize,
    visible_rows: usize,
    focus: usize,
) -> usize {
    let max_scroll = total.saturating_sub(visible_rows);
    if visible_rows == 0 {
        return 0;
    }
    if focus < scroll {
        focus.min(max_scroll)
    } else if focus >= scroll + visible_rows {
        (focus + 1 - visible_rows).min(max_scroll)
    } else {
        scroll.min(max_scroll)
    }
}

/// 窗口内可见的条目：(条目序号, 相对行号)。渲染带同一 `scroll`，
/// 因此这份映射就是"第几行画的是第几个条目"。
fn scrolled_rows(
    total: usize,
    visible_rows: usize,
    scroll: usize,
) -> impl Iterator<Item = (usize, u16)> + Clone {
    (scroll.min(total)..total)
        .take(visible_rows)
        .enumerate()
        .map(|(offset, idx)| (idx, offset as u16))
}

pub(crate) fn about_layout(frame: &mut Frame, area: Rect, theme: &Theme) -> (Rect, Rect) {
    modal_block(frame, area, theme, " about ");
    let inner = area.inner(ratatui::layout::Margin {
        horizontal: 1,
        vertical: 1,
    });
    let version = Rect::new(
        area.x.saturating_add(1),
        area.y + area.height.saturating_sub(1),
        area.width.saturating_sub(2),
        1,
    );
    (inner, version)
}

fn draw_about_modal(frame: &mut Frame, app: &mut App, size: Rect) {
    let area = centered_rect(70, 22, size);
    let (inner, version_area) = about_layout(frame, area, &app.theme);

    #[cfg(feature = "easter-egg")]
    let phase = app.about_egg.phase;
    #[cfg(feature = "easter-egg")]
    let mascot_active = phase == crate::app::about::EasterEggPhase::Active;
    #[cfg(not(feature = "easter-egg"))]
    let mascot_active = false;

    // 迸发期间扫过线之上已经是彩蛋内容，因此那一段也走形象分支。
    if mascot_active {
        #[cfg(feature = "easter-egg")]
        draw_about_mascot(frame, app, inner);
    } else {
        #[cfg(feature = "easter-egg")]
        if phase == crate::app::about::EasterEggPhase::Bursting {
            draw_about_mascot(frame, app, inner);
        } else {
            draw_about_static(frame, &app.theme, inner);
        }
        #[cfg(not(feature = "easter-egg"))]
        draw_about_static(frame, &app.theme, inner);

        // 蓄力的逐格填充与迸发的扫过都压在内容之上。
        #[cfg(feature = "easter-egg")]
        draw_about_noise(frame, app, inner);
    }

    #[cfg(feature = "easter-egg")]
    {
        app.about_egg.version_hit = Some(version_area.into());
    }

    draw_about_version(frame, app, version_area);

    // 彩蛋激活后边框（含底部文字所在的那一行）逆时针循环流动噪点色。
    #[cfg(feature = "easter-egg")]
    if mascot_active {
        draw_about_border_flow(frame, app, area);
    }
}

/// 未触发彩蛋时的 about 内容：左侧点阵形象 + 右侧文本。
pub(crate) fn draw_about_static(frame: &mut Frame, theme: &Theme, inner: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(inner);

    draw_about_braille(frame, theme, chunks[0]);
    draw_about_text(frame, theme, chunks[1]);
}

/// 底部的版本信息行。激活后换成形象的表情。
fn draw_about_version(frame: &mut Frame, app: &App, area: Rect) {
    #[cfg(feature = "easter-egg")]
    if app.about_egg.phase == crate::app::about::EasterEggPhase::Active {
        use crate::render::mascot;
        use ratatui::layout::Alignment;

        frame.render_widget(
            Paragraph::new(mascot::MASCOT_CAPTION)
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(app.theme.color_accent2())
                        .bg(app.theme.color_surface()),
                ),
            area,
        );
        return;
    }

    draw_version_line(frame, &app.theme, area);
}

pub(crate) fn draw_version_line(frame: &mut Frame, theme: &Theme, area: Rect) {
    frame.render_widget(
        Paragraph::new(about_version_line(theme.color_accent())).style(base_bg_style(theme)),
        area,
    );
}

/// 内容区的噪点：蓄力期逐格随机填满，填满后静止，迸发期自下向上消失。
///
/// 两阶段共用一套逐格绘制：蓄力决定“哪些格已填充”，迸发决定“哪些行还没被扫掉”。
#[cfg(feature = "easter-egg")]
fn draw_about_noise(frame: &mut Frame, app: &App, inner: Rect) {
    use crate::app::about::EasterEggPhase;
    use crate::render::mascot;
    use ratatui::style::Style;

    /// 噪点每隔这么久换一次配色：蓄力期借此闪动，迸发期冻结不再变化。
    const NOISE_STEP_MS: u64 = 60;

    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(started_at) = app.about_egg.phase_started_at else {
        return;
    };
    let elapsed = started_at.elapsed();

    // sweep_line：扫过线。此行及其下方的噪点已被扫掉，露出下面的彩蛋内容；
    // 线以上仍是噪点。线从内容区下沿起步、向上推进，因此消失是自下向上的。
    let (progress, sweep_line, seed) = match app.about_egg.phase {
        EasterEggPhase::Charging => {
            let p = (elapsed.as_secs_f32() / mascot::CHARGE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
            let seed = elapsed.as_millis() as u64 / NOISE_STEP_MS;
            (p, inner.y + inner.height, seed)
        }
        EasterEggPhase::Bursting => {
            let t = (elapsed.as_secs_f32() / mascot::BURST_DURATION.as_secs_f32()).clamp(0.0, 1.0);
            let swept = (t * inner.height as f32).round() as u16;
            // 冻结在蓄力最后一帧的配色上，填满之后噪点便不再闪动。
            let seed = mascot::CHARGE_DURATION.as_millis() as u64 / NOISE_STEP_MS;
            (1.0, inner.y + inner.height.saturating_sub(swept), seed)
        }
        EasterEggPhase::Idle | EasterEggPhase::Active => return,
    };

    let buf = frame.buffer_mut();

    for row in 0..inner.height {
        let y = inner.y + row;
        // 已被扫过的行留给下层的彩蛋内容。
        if y >= sweep_line {
            continue;
        }
        for col in 0..inner.width {
            let x = inner.x + col;
            if !mascot::cell_filled(col, row, progress) {
                continue;
            }
            let (upper, lower) = mascot::noise_cell_colors(col, row, seed);
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(mascot::HALF_BLOCK)
                    .set_style(Style::default().fg(upper).bg(lower));
            }
        }
    }
}

/// 彩蛋激活后的边框：噪点色沿边框逆时针循环流动。
///
/// 覆盖整圈边框，底部那一行正是版本文字所在处，因此文字也随之流动。
#[cfg(feature = "easter-egg")]
fn draw_about_border_flow(frame: &mut Frame, app: &App, area: Rect) {
    use crate::render::mascot;

    if area.width < 2 || area.height < 2 {
        return;
    }
    let Some(started_at) = app.about_egg.mascot_activated_at else {
        return;
    };

    // 相位随时间推进，颜色便沿环行进；除数越小流动越快。
    let phase = started_at.elapsed().as_millis() as u64 / 45;

    let left = area.x;
    let right = area.x + area.width - 1;
    let top = area.y;
    let bottom = area.y + area.height - 1;

    // 逆时针：左上 → 下（左边）→ 右（底边）→ 上（右边）→ 左（顶边）。
    let ring = (top..=bottom)
        .map(|y| (left, y))
        .chain((left + 1..=right).map(|x| (x, bottom)))
        .chain((top..bottom).rev().map(|y| (right, y)))
        .chain((left + 1..right).rev().map(|x| (x, top)));

    let buf = frame.buffer_mut();
    for (pos, (x, y)) in ring.enumerate() {
        let color = mascot::border_flow_color(pos as u16, phase);
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_fg(color);
        }
    }
}

/// 彩蛋激活后的内容：背景弹幕铺满内容区，形象居中压在上面，点击可播放果冻动画。
#[cfg(feature = "easter-egg")]
fn draw_about_mascot(frame: &mut Frame, app: &mut App, inner: Rect) {
    use crate::render::{danmaku, mascot, mascot_frames};

    if let Some(started_at) = app.about_egg.danmaku_started_at {
        let palette = danmaku::Palette {
            base: app.theme.color_subtext(),
            accents: [
                app.theme.color_accent(),
                app.theme.color_accent2(),
                app.theme.color_accent3(),
            ],
        };
        danmaku::draw(
            frame.buffer_mut(),
            inner,
            app.about_egg.danmaku_seed,
            started_at.elapsed(),
            palette,
        );
    }

    let frame_data = match app.about_egg.jelly_started_at {
        Some(started_at) => mascot::jelly_frame(started_at.elapsed()),
        None => mascot::idle_frame(),
    };

    // 命中区域固定用基准尺寸：果冻形变时形象忽胖忽瘦，跟着变会让点击手感发飘。
    let hit_rect = centered_in(inner, mascot_frames::BASE_WIDTH, mascot_frames::BASE_HEIGHT);
    app.about_egg.mascot_hit = Some(hit_rect.into());

    let draw_rect = centered_in(inner, frame_data.width, frame_data.height);
    if draw_rect.width == 0 || draw_rect.height == 0 {
        return;
    }

    mascot::draw_frame(
        frame_data,
        frame.buffer_mut(),
        draw_rect,
        app.theme.color_subtext(),
        app.theme.color_surface(),
    );
}

/// 在 `outer` 内居中放置一个 `width` x `height` 的区域，并裁到 `outer` 之内。
#[cfg(feature = "easter-egg")]
fn centered_in(outer: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(outer.width);
    let h = height.min(outer.height);
    Rect {
        x: outer.x + outer.width.saturating_sub(w) / 2,
        y: outer.y + outer.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    }
}

fn draw_about_braille(frame: &mut Frame, theme: &Theme, area: Rect) {
    if area.is_empty() {
        return;
    }
    let lines = about_braille_lines(usize::from(area.width), usize::from(area.height));
    frame.render_widget(
        Paragraph::new(lines).style(
            Style::default()
                .fg(theme.color_text())
                .bg(theme.color_surface()),
        ),
        area,
    );
}

fn draw_about_text(frame: &mut Frame, theme: &Theme, area: Rect) {
    if area.is_empty() {
        return;
    }

    let info = about_info();
    let max_width = usize::from(area.width);
    let mut lines = Vec::with_capacity(info.links.len() + 2);
    for (key, value) in &info.links {
        let text = if key.eq_ignore_ascii_case("github_url") {
            Cow::Borrowed(value.as_str())
        } else {
            Cow::Owned(format!("{key}: {value}"))
        };
        wrap_text(text, max_width, &mut lines);
    }
    lines.push(Line::default());
    wrap_text(Cow::Borrowed(&info.description), max_width, &mut lines);

    let width = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .clamp(1, max_width) as u16;
    let height = (lines.len() as u16).min(area.height);
    let text_area = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let surface = theme.color_surface();
    let style = Style::default().fg(theme.color_text()).bg(surface);
    for line in &mut lines {
        line.style = style;
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(surface))
            .wrap(ratatui::widgets::Wrap { trim: false }),
        text_area,
    );
}

/// Wrap at terminal columns, keeping a wide glyph intact even at width one.
fn wrap_text(text: Cow<'static, str>, width: usize, lines: &mut Vec<Line<'static>>) {
    let mut start = 0;
    let mut used = 0;
    for (pos, ch) in text.char_indices() {
        let w = ch.width().unwrap_or(0);
        if used + w > width && pos != start {
            lines.push(Line::from(text[start..pos].to_owned()));
            start = pos;
            used = 0;
        }
        used += w;
    }
    lines.push(if start == 0 {
        Line::raw(text)
    } else {
        Line::from(text[start..].to_owned())
    });
}

fn about_braille_lines(width: usize, height: usize) -> Vec<Line<'static>> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut lines = vec![Line::default(); height];
    let Some(art) = select_about_braille_art(width, height, &about_info().braille_images) else {
        return lines;
    };

    // 声明的高度包含首尾留白，按实际有图案的行数垂直居中。
    let rows: Vec<_> = art.art.lines().map(str::trim_end).collect();
    let Some(first) = rows.iter().position(|row| !row.is_empty()) else {
        return lines;
    };
    let last = rows.iter().rposition(|row| !row.is_empty()).unwrap();
    let rows = &rows[first..=last];
    let canvas_width = rows
        .iter()
        .map(|row| row.chars().count())
        .fold(art.width, usize::max);
    let left = width.saturating_sub(canvas_width) / 2;
    let top = height.saturating_sub(rows.len()) / 2;
    for (line, row) in lines[top..].iter_mut().zip(rows) {
        *line = Line::from(vec![Span::raw(" ".repeat(left)), Span::raw(*row)]);
    }
    lines
}

fn select_about_braille_art(
    width: usize,
    height: usize,
    arts: &[BrailleImage],
) -> Option<&BrailleImage> {
    let mut best_fit: Option<(&BrailleImage, u128)> = None;
    for art in arts {
        if art.width == 0 || art.height == 0 {
            continue;
        }
        if art.width <= width && art.height <= height {
            let score = (art.width as u128) * (art.height as u128);
            let should_replace = best_fit
                .as_ref()
                .map(|(_, best_score)| score > *best_score)
                .unwrap_or(true);
            if should_replace {
                best_fit = Some((art, score));
            }
        }
    }

    if let Some((art, _)) = best_fit {
        return Some(art);
    }

    arts.iter()
        .filter(|art| art.width > 0 && art.height > 0)
        .min_by_key(|art| {
            let dw = art.width.saturating_sub(width) as u128;
            let dh = art.height.saturating_sub(height) as u128;
            let overflow = dw.saturating_mul(dh).saturating_add(dw).saturating_add(dh);
            let area = (art.width as u128).saturating_mul(art.height as u128);
            (overflow, area)
        })
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(12);
    let h = height.min(area.height.saturating_sub(2)).max(5);
    Rect {
        x: area.x + area.width.saturating_sub(w) / 2,
        y: area.y + area.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    }
}

fn base_bg_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.color_subtext())
        .bg(theme.color_surface())
}

fn download_quality_label(lang: Language, quality: DownloadQuality, vip: bool) -> &'static str {
    match quality {
        DownloadQuality::Follow => match lang {
            Language::Zh => "跟随播放音质",
            Language::En => "Follow playback quality",
        },
        DownloadQuality::Fixed(level) => audio_quality_label(lang, level.clamp_for_vip(vip)),
    }
}

fn audio_quality_label(lang: Language, quality: AudioQuality) -> &'static str {
    match lang {
        Language::Zh => match quality {
            AudioQuality::Standard => "标准",
            AudioQuality::Higher => "较高",
            AudioQuality::Exhigh => "极高",
            AudioQuality::Lossless => "无损",
            AudioQuality::Hires => "Hi-Res",
            AudioQuality::Jyeffect => "高清环绕声",
            AudioQuality::Sky => "沉浸环绕声",
            AudioQuality::Dolby => "杜比全景声",
            AudioQuality::Jymaster => "超清母带",
        },
        Language::En => match quality {
            AudioQuality::Standard => "Standard",
            AudioQuality::Higher => "Higher",
            AudioQuality::Exhigh => "Exhigh",
            AudioQuality::Lossless => "Lossless",
            AudioQuality::Hires => "Hi-Res",
            AudioQuality::Jyeffect => "JYEffect",
            AudioQuality::Sky => "Sky",
            AudioQuality::Dolby => "Dolby",
            AudioQuality::Jymaster => "JYMaster",
        },
    }
}

#[cfg(test)]
mod tests;
