use super::*;
use crate::render::cover_pipeline::{CoverKey, CoverPipeline, CoverSource, CoverStatus};
use std::time::{Duration, Instant};

fn source(protocol: GraphicsProtocol) -> (CoverPipeline, CoverKey) {
    let mut covers = CoverPipeline::new(WakeSignal::default());
    let key = CoverKey {
        hash: 777,
        width: 6,
        height: 4,
        format: Format {
            protocol,
            cell: (4, 6),
            tmux: false,
        },
    };
    let image = Arc::new(DynamicImage::ImageRgba8(RgbaImage::from_fn(
        24,
        24,
        |x, y| image::Rgba([(x / 4 * 40) as u8, (y / 6 * 60) as u8, 20, 255]),
    )));
    let mut encoded = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    covers.begin_frame();
    covers.request(key, &encoded.into_inner().into(), CoverSource::Playback);
    covers.end_frame();
    let deadline = Instant::now() + Duration::from_secs(3);
    while covers.status(key) != CoverStatus::Ready {
        covers.poll();
        assert!(
            Instant::now() < deadline,
            "native encoding: {:?}",
            covers.status(key)
        );
        std::thread::yield_now();
    }
    (covers, key)
}

fn composed(
    covers: &CoverPipeline,
    key: CoverKey,
    dx: i16,
    source_row: u16,
    overlay: Option<Rect>,
) -> Buffer {
    let area = Rect::new(0, 0, 6, 4);
    let mut buffer = Buffer::empty(area);
    covers.paint(&mut buffer, area, area, dx, source_row, key);
    if let Some(mask) = overlay {
        for (x, y) in mask.positions().map(|p| (p.x, p.y)) {
            buffer[(x, y)] = Cell::new("M");
        }
    }
    covers.compose(&mut buffer);
    buffer
}

fn output(layer: &Layer) -> Vec<u8> {
    let mut bytes = Vec::new();
    layer
        .flush(
            &mut ratatui::backend::CrosstermBackend::new(&mut bytes),
            None,
        )
        .unwrap();
    bytes
}

#[test]
fn raster_draw_and_kitty_retirement_restore_the_input_cursor_in_the_same_batch() {
    use ratatui::backend::CrosstermBackend;
    for protocol in [
        GraphicsProtocol::Sixel,
        GraphicsProtocol::Iterm2,
        GraphicsProtocol::Kitty,
    ] {
        let (mut covers, key) = source(protocol);
        let full = composed(&covers, key, 0, 0, None);
        if protocol == GraphicsProtocol::Kitty {
            covers.begin_frame();
            covers.end_frame();
            covers.compose(&mut Buffer::empty(full.area));
        }
        let cursor = Position::new(5, 1);
        // Without VT, Crossterm moves the real Windows console cursor instead
        // of writing ANSI to the supplied buffer. Check the backend position.
        #[cfg(windows)]
        if !crossterm::ansi_support::supports_ansi() {
            let mut backend = ratatui::backend::TestBackend::new(6, 4);
            covers.layer.flush(&mut backend, Some(cursor)).unwrap();
            backend.assert_cursor_position(cursor);
            backend.set_cursor_position((0, 0)).unwrap();
            covers.layer.flush(&mut backend, Some(cursor)).unwrap();
            backend.assert_cursor_position((0, 0));
            continue;
        }
        let mut bytes = Vec::new();
        let mut backend = CrosstermBackend::new(&mut bytes);
        covers.layer.flush(&mut backend, Some(cursor)).unwrap();
        let batch = String::from_utf8(bytes).unwrap();
        assert!(batch.contains(if protocol == GraphicsProtocol::Kitty {
            "a=d,d=I"
        } else {
            "\x1b7"
        }));
        assert!(batch.ends_with("\x1b[2;6H"), "{protocol:?}");
        let mut idle = Vec::new();
        covers
            .layer
            .flush(&mut CrosstermBackend::new(&mut idle), Some(cursor))
            .unwrap();
        assert!(idle.is_empty());
    }
}

#[test]
fn kitty_transmits_at_first_visible_cell_then_only_moves_positioned_placeholders() {
    let (mut covers, key) = source(GraphicsProtocol::Kitty);
    let hidden = composed(&covers, key, 0, 0, Some(Rect::new(0, 0, 6, 4)));
    assert!(hidden.content.iter().all(|c| c.symbol() == "M"));
    let buf = composed(&covers, key, -2, 1, Some(Rect::new(0, 0, 1, 2)));
    let first = buf[(1, 0)].symbol();
    assert!(first.contains("a=T,U=1") && first.contains("s=24,v=24,c=6,r=4"));
    let (transmission, marks) = first.split_once(wire::PLACEHOLDER).unwrap();
    assert_eq!(marks.chars().take(2).collect::<String>(), "\u{30d}\u{310}");
    let raw = base64_simd::STANDARD
        .decode_to_vec(
            transmission
                .split_once(';')
                .unwrap()
                .1
                .trim_end_matches("\x1b\\")
                .as_bytes(),
        )
        .unwrap();
    assert_eq!(raw.len(), 24 * 24 * 4);
    assert_eq!(buf[(0, 0)].symbol(), "M");
    let full = composed(&covers, key, 0, 0, None);
    assert!(
        full.content
            .iter()
            .all(|c| c.symbol().starts_with(wire::PLACEHOLDER) && !c.symbol().contains("_G"))
    );
    assert_eq!(full[(3, 1)].symbol(), &first[transmission.len()..]);
    assert!(output(&covers.layer).is_empty());
    covers.begin_frame();
    covers.end_frame();
    covers.compose(&mut Buffer::empty(full.area));
    assert!(
        String::from_utf8(output(&covers.layer))
            .unwrap()
            .contains("a=d,d=I")
    );
    assert!(output(&covers.layer).is_empty());
}

fn decode(protocol: GraphicsProtocol, encoded: &str) -> RgbaImage {
    if protocol == GraphicsProtocol::Sixel {
        let data = encoded
            .strip_prefix("\x1b7")
            .unwrap()
            .strip_suffix("\x1b8")
            .unwrap();
        let image = icy_sixel::SixelImage::decode(data.as_bytes()).unwrap();
        RgbaImage::from_raw(image.width as u32, image.height as u32, image.pixels).unwrap()
    } else {
        let png = encoded
            .split_once(':')
            .unwrap()
            .1
            .split_once('\x07')
            .unwrap()
            .0;
        let bytes = base64_simd::STANDARD.decode_to_vec(png.as_bytes()).unwrap();
        image::load_from_memory(&bytes).unwrap().to_rgba8()
    }
}

#[test]
fn leaving_a_raster_cover_repaints_text_and_blank_columns_through_terminal_diff() {
    use ratatui::{Terminal, backend::TestBackend};
    for protocol in [GraphicsProtocol::Sixel, GraphicsProtocol::Iterm2] {
        let (covers, key) = source(protocol);
        let mut terminal = Terminal::new(TestBackend::new(6, 4)).unwrap();
        // Paint a prior text screen so each column to be erased is observable.
        terminal
            .draw(|f| f.buffer_mut().content.fill(Cell::new("X")))
            .unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                covers.paint(f.buffer_mut(), area, area, 0, 0, key);
                covers.compose(f.buffer_mut());
            })
            .unwrap();
        covers.layer.flush(terminal.backend_mut(), None).unwrap();
        terminal
            .draw(|f| {
                f.buffer_mut()[(1, 1)].set_char('T');
                covers.compose(f.buffer_mut());
            })
            .unwrap();
        let b = terminal.backend().buffer();
        for p in b.area.positions() {
            assert_eq!(b[p].symbol(), if (p.x, p.y) == (1, 1) { "T" } else { " " });
        }
    }
}

#[test]
fn raster_protocols_only_send_visible_pixels_and_restore_full_frame_from_cache() {
    for protocol in [GraphicsProtocol::Iterm2, GraphicsProtocol::Sixel] {
        let (mut covers, key) = source(protocol);
        let full = composed(&covers, key, 0, 0, None);
        let original = output(&covers.layer);
        assert!(!original.is_empty());
        composed(&covers, key, 0, 0, None);
        assert!(output(&covers.layer).is_empty());
        let mask = Rect::new(1, 1, 2, 1);
        let mut drawn = HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while drawn.len() < 4 {
            covers.poll();
            let clipped = composed(&covers, key, -2, 1, Some(mask));
            assert_eq!(clipped[(1, 1)].symbol(), "M");
            for (left, top, cell) in &covers.layer.0.borrow().output {
                let pixels = decode(protocol, cell.symbol());
                let area = Rect::new(
                    *left,
                    *top,
                    (pixels.width() / 4) as u16,
                    (pixels.height() / 6) as u16,
                );
                assert!(!area.intersects(mask));
                assert!(area.right() <= 4 && area.bottom() <= 3);
                let pixel = pixels[(1, 1)].0;
                assert!(
                    pixel[0].abs_diff((area.x as u8 + 2) * 40) <= 4,
                    "{protocol:?} {pixel:?}"
                );
                assert!(
                    pixel[1].abs_diff((area.y as u8 + 1) * 60) <= 4,
                    "{protocol:?} {pixel:?}"
                );
                drawn.insert(area);
            }
            output(&covers.layer);
            assert!(Instant::now() < deadline, "clipped {protocol:?} {drawn:?}");
            std::thread::yield_now();
        }
        assert_eq!(drawn.iter().map(|r| r.area() as usize).sum::<usize>(), 10);
        assert_eq!(composed(&covers, key, 0, 0, None), full);
        assert_eq!(output(&covers.layer), original);
        composed(&covers, key, -2, 1, Some(mask));
        assert_eq!(covers.layer.0.borrow().output.len(), 4);
        assert!(covers.layer.0.borrow().pending.is_empty());
        output(&covers.layer);
        composed(&covers, key, -2, 1, Some(mask));
        assert!(output(&covers.layer).is_empty());
    }
}

#[test]
fn protocol_or_cell_size_changes_do_not_reuse_the_wrong_encoded_surface() {
    let (covers, mut key) = source(GraphicsProtocol::Iterm2);
    key.format.cell = (7, 14);
    assert_eq!(covers.status(key), CoverStatus::Loading);
    key.format.cell = (4, 6);
    key.format.protocol = GraphicsProtocol::Sixel;
    assert_eq!(covers.status(key), CoverStatus::Loading);
}

#[test]
fn tmux_wraps_each_kitty_chunk_and_frees_only_its_own_image() {
    let mut cells = Buffer::empty(Rect::new(0, 0, 10, 4));
    let pixels = RgbaImage::new(40, 24);
    let data = wire::kitty(772, true, &pixels, &mut cells).unwrap();
    assert_eq!(data.matches("\x1bPtmux;\x1b\x1b_G").count(), 2);
    assert_eq!(data.matches("m=1;").count(), 1);
    assert!(data.contains("m=0;"));
    assert_eq!(
        wire::delete(772, true),
        "\x1bPtmux;\x1b\x1b_Ga=d,d=I,i=772,q=2\x1b\x1b\\\x1b\\"
    );
}
