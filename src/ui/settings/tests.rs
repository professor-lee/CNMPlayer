use super::*;

fn keybind_row_count() -> usize {
    crate::app::settings_controller::keybind_rows().len()
}

/// 编辑态横向窗口：光标在窗口内不动；撞到边界时**一次只挪一个字符**。
#[test]
fn path_window_only_scrolls_at_the_edges() {
    // 窗口内：不动（文本不跟着每一次光标移动一起滑）。
    assert_eq!(adjust_path_window(10, 15..16, 20), 10);
    assert_eq!(adjust_path_window(0, 19..20, 20), 0);

    // 撞右边界：露出完整反显区域，不把宽字素裁掉。
    assert_eq!(adjust_path_window(0, 19..21, 20), 1);
    assert_eq!(adjust_path_window(0, 20..21, 20), 1);
    assert_eq!(adjust_path_window(5, 25..26, 20), 6);
    assert!(agent_in_window(20, adjust_path_window(0, 20..21, 20), 20));

    // 撞左边界：只挪一格。
    assert_eq!(adjust_path_window(10, 9..10, 20), 9);
    assert!(agent_in_window(9, adjust_path_window(10, 9..10, 20), 20));

    // 一次性跳很远（Home / End / 点击）：对齐到光标那一端。
    assert_eq!(adjust_path_window(100, 5..6, 20), 5);
    assert_eq!(adjust_path_window(0, 200..201, 20), 181);
    assert!(agent_in_window(
        200,
        adjust_path_window(0, 200..201, 20),
        20
    ));

    // 宽度 0 时不滚动。
    assert_eq!(adjust_path_window(7, 0..1, 0), 0);
}

fn agent_in_window(caret_col: usize, window: usize, width: usize) -> bool {
    caret_col >= window && caret_col < window + width
}

#[test]
fn caret_column_counts_wide_chars() {
    // "/tmp/" 5 列；再接 "音乐" 各占两列。
    assert_eq!(caret_cells("/tmp/音乐", 5), 5..7);
    assert_eq!(caret_cells("/tmp/音乐", 6), 7..9);
    assert_eq!(caret_cells("/tmp/音乐", 7), 9..10);
    assert_eq!(caret_cells("/tmp/音乐", 0), 0..1);
}

#[test]
fn download_editor_uses_painted_cells_for_caret_and_scroll() {
    use crate::app::settings_controller::SettingsTextEdit;
    use crate::data::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let config = Config::default();
    let theme = Theme::default();
    for fullscreen in [false, true] {
        for name in ["لا", "ｶﾞ"] {
            for prefix in ["/tmp/", "/a/very/long/directory/"] {
                let mut edit = SettingsTextEdit::new(format!("{prefix}{name}X"));
                let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
                for at_end in [true, false] {
                    let mut row = Rect::default();
                    terminal
                        .draw(|frame| {
                            let panel = SettingsPanel {
                                area: frame.area(),
                                theme: &theme,
                                config: &config,
                                language: Language::En,
                                vip: false,
                                fullscreen,
                            };
                            let rows = panel.download(frame, 1, true, "", Some(&mut edit), false);
                            row = rows.iter().nth(1).unwrap().1;
                        })
                        .unwrap();
                    let start = row.x + "  Download Path: ".len() as u16;
                    let x = (start + prefix.len() as u16 + 2).min(row.right() - 2);
                    let buf = terminal.backend().buffer();
                    assert_eq!(buf[(x, row.y)].symbol(), "X", "{}", edit.buffer);
                    let caret = x + u16::from(at_end);
                    assert!(buf[(caret, row.y)].modifier.contains(Modifier::REVERSED));
                    edit.move_cursor(-1);
                }
            }
        }
    }
}

#[test]
fn download_path_clips_whole_graphemes_at_both_edges() {
    use crate::app::settings_controller::SettingsTextEdit;
    use crate::data::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    let config = Config::default();
    let theme = Theme::default();
    let path = "/1234567890123ｶﾞ";
    let mut terminal = Terminal::new(TestBackend::new(38, 22)).unwrap();
    let mut edit = SettingsTextEdit::new(path.into());
    edit.home();
    // Static, Home, each Right up to and inside the final grapheme, then End.
    for step in 0..=17 {
        let editing = step != 0;
        match step {
            0 | 1 => {}
            17 => edit.end(),
            _ => edit.move_cursor(1),
        }
        let mut row = Rect::default();
        terminal
            .draw(|frame| {
                let panel = SettingsPanel {
                    area: centered_rect(70, 20, frame.area()),
                    theme: &theme,
                    config: &config,
                    language: Language::En,
                    vip: false,
                    fullscreen: false,
                };
                let rows =
                    panel.download(frame, 1, true, path, editing.then_some(&mut edit), false);
                row = rows.iter().nth(1).unwrap().1;
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let right = row.right();
        if edit.cursor < 14 {
            assert_eq!(buf[(right - 2, row.y)].symbol(), "3");
            assert_eq!(buf[(right - 1, row.y)].symbol(), " ");
        } else if edit.cursor < 16 {
            let cell = &buf[(right - 2, row.y)];
            assert_eq!(cell.symbol(), "ｶﾞ");
            assert!(cell.modifier.contains(Modifier::REVERSED));
        } else {
            assert_eq!(buf[(right - 3, row.y)].symbol(), "ｶﾞ");
            assert!(
                buf[(right - 1, row.y)]
                    .modifier
                    .contains(Modifier::REVERSED)
            );
        }
    }
    let (text, caret) = path_window("ｶﾞXY", 4, 4, 1);
    assert_eq!((text.as_ref(), caret), (" XY", 3));
}

/// 窗口串：从 `start_col` 起截断，光标下标按窗口内字符位置给出。
#[test]
fn path_window_slices_from_the_start_column() {
    let (visible, caret) = path_window("abcdef", 6, 3, 2);
    assert_eq!(visible, "cde");
    assert_eq!(caret, visible.chars().count(), "光标在串尾时跟在最后");

    let (visible, caret) = path_window("abcdef", 3, 3, 2);
    assert_eq!(visible, "cde");
    assert_eq!(caret, 1);
}

/// 焦点条目必须始终落在可视窗口内——否则键盘选中的那一行点不到，
/// 鼠标点的行也不是看到的那一行。
#[test]
fn focused_keybind_row_is_always_inside_the_window() {
    let total = keybind_row_count();

    for visible_rows in 1..=total {
        for start_scroll in 0..=total {
            for focus in 0..total {
                let scroll = scroll_for_focus(start_scroll, total, visible_rows, focus);
                let end = (scroll + visible_rows).min(total);

                assert!(
                    scroll <= focus && focus < end,
                    "visible_rows={visible_rows} start_scroll={start_scroll} \
                     focus={focus} scroll={scroll}"
                );
            }
        }
    }
}

/// 应用内滚动语义：焦点还在窗口内时视口不动，越过边界才滚，
/// 且只滚到刚好把焦点行露出来（不持续把焦点钉在窗口底边）。
#[test]
fn keybind_scroll_only_moves_on_boundary_crossing() {
    let total = keybind_row_count();

    // 焦点在窗口 [4, 12) 内：视口不动。
    assert_eq!(scroll_for_focus(4, total, 8, 6), 4);
    assert_eq!(scroll_for_focus(4, total, 8, 11), 4);
    // 越过下边界：只滚一格，焦点贴底。
    assert_eq!(scroll_for_focus(4, total, 8, 12), 5);
    // 越过上边界：只滚一格，焦点贴顶。
    assert_eq!(scroll_for_focus(6, total, 8, 5), 5);
    // 视口增长到装下全部内容：钳制回 0。
    assert_eq!(scroll_for_focus(6, total, total, 10), 0);
}

#[test]
fn scroll_is_zero_when_everything_fits() {
    assert_eq!(scroll_for_focus(7, 23, 23, 19), 0);
    assert_eq!(scroll_for_focus(7, 23, 40, 19), 0);
}

/// 命中区行号必须与渲染行号一致：条目 i 画在 `i - scroll` 行。
#[test]
fn scrolled_rows_match_the_rendered_offsets() {
    for scroll in [0usize, 1, 7, 12] {
        let rows: Vec<_> = scrolled_rows(keybind_row_count(), 8, scroll).collect();
        for (idx, offset) in &rows {
            assert_eq!(*idx as isize - *offset as isize, scroll as isize);
            assert!(*offset < 8);
        }
        // 窗口内的条目一个不漏
        let expected: Vec<usize> = (scroll..keybind_row_count()).take(8).collect();
        let got: Vec<usize> = rows.iter().map(|(idx, _)| *idx).collect();
        assert_eq!(got, expected);
    }
}

#[test]
fn scrolled_rows_is_empty_without_room() {
    assert_eq!(scrolled_rows(keybind_row_count(), 0, 3).next(), None);
}

/// about 左侧 logo 在各种高度下都垂直居中：上下空行差不超过 1。
#[test]
fn about_logo_is_vertically_centered() {
    for (width, height) in [(27, 20), (27, 14), (22, 12), (20, 10)] {
        let lines = about_braille_lines(width, height);
        let ink: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| !line.to_string().trim().is_empty())
            .map(|(idx, _)| idx)
            .collect();
        let (first, last) = (ink[0], *ink.last().unwrap());
        let below = height - 1 - last;
        assert!(
            first.abs_diff(below) <= 1,
            "{width}x{height}: 上 {first} 行、下 {below} 行"
        );
    }
}
