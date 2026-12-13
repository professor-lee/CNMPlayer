use super::{Rect, drawer, home_sidebar_geometry};

#[test]
fn home_sidebar_translates_full_width_even_at_the_first_visible_cell() {
    for area in [Rect::new(0, 0, 120, 36), Rect::new(4, 3, 60, 20)] {
        let (full, _) = home_sidebar_geometry(area, 1.0);
        for progress in [0.0, 0.01, 0.1, 0.5, 0.9, 1.0, 0.5, 0.01, 0.0] {
            let (panel, dx) = home_sidebar_geometry(area, progress);
            assert_eq!(
                panel, full,
                "contents must never reflow during either direction"
            );
            let visible = drawer::translated_clip(panel, dx, area);
            if progress == 0.0 {
                assert!(visible.is_empty());
            } else if !visible.is_empty() {
                assert_eq!(visible.x, area.x);
                assert_eq!(visible.width as i32, i32::from(full.width) + dx);
                assert_eq!(visible.height, area.height);
            }
        }
    }
}
