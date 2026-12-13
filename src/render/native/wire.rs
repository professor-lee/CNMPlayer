//! Escape sequences are carried separately from movable cells. In particular,
//! clipping column zero must not discard a Kitty transmission.
use super::{Format, GraphicsProtocol};
use image::{ImageEncoder, RgbaImage};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    style::Color,
};
use std::fmt::Write;
use std::num::NonZeroU16;

pub(super) const PLACEHOLDER: char = '\u{10eeee}';

// Kitty's rowcolumn-diacritics.txt, in wire order (not Unicode numeric order).
// https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders
const MARKS: &[u32] = &[
    0x305, 0x30d, 0x30e, 0x310, 0x312, 0x33d, 0x33e, 0x33f, 0x346, 0x34a, 0x34b, 0x34c, 0x350,
    0x351, 0x352, 0x357, 0x35b, 0x363, 0x364, 0x365, 0x366, 0x367, 0x368, 0x369, 0x36a, 0x36b,
    0x36c, 0x36d, 0x36e, 0x36f, 0x483, 0x484, 0x485, 0x486, 0x487, 0x592, 0x593, 0x594, 0x595,
    0x597, 0x598, 0x599, 0x59c, 0x59d, 0x59e, 0x59f, 0x5a0, 0x5a1, 0x5a8, 0x5a9, 0x5ab, 0x5ac,
    0x5af, 0x5c4, 0x610, 0x611, 0x612, 0x613, 0x614, 0x615, 0x616, 0x617, 0x657, 0x658, 0x659,
    0x65a, 0x65b, 0x65d, 0x65e, 0x6d6, 0x6d7, 0x6d8, 0x6d9, 0x6da, 0x6db, 0x6dc, 0x6df, 0x6e0,
    0x6e1, 0x6e2, 0x6e4, 0x6e7, 0x6e8, 0x6eb, 0x6ec, 0x730, 0x732, 0x733, 0x735, 0x736, 0x73a,
    0x73d, 0x73f, 0x740, 0x741, 0x743, 0x745, 0x747, 0x749, 0x74a, 0x7eb, 0x7ec, 0x7ed, 0x7ee,
    0x7ef, 0x7f0, 0x7f1, 0x7f3, 0x816, 0x817, 0x818, 0x819, 0x81b, 0x81c, 0x81d, 0x81e, 0x81f,
    0x820, 0x821, 0x822, 0x823, 0x825, 0x826, 0x827, 0x829, 0x82a, 0x82b, 0x82c, 0x82d, 0x951,
    0x953, 0x954, 0xf82, 0xf83, 0xf86, 0xf87, 0x135d, 0x135e, 0x135f, 0x17dd, 0x193a, 0x1a17,
    0x1a75, 0x1a76, 0x1a77, 0x1a78, 0x1a79, 0x1a7a, 0x1a7b, 0x1a7c, 0x1b6b, 0x1b6d, 0x1b6e, 0x1b6f,
    0x1b70, 0x1b71, 0x1b72, 0x1b73, 0x1cd0, 0x1cd1, 0x1cd2, 0x1cda, 0x1cdb, 0x1ce0, 0x1dc0, 0x1dc1,
    0x1dc3, 0x1dc4, 0x1dc5, 0x1dc6, 0x1dc7, 0x1dc8, 0x1dc9, 0x1dcb, 0x1dcc, 0x1dd1, 0x1dd2, 0x1dd3,
    0x1dd4, 0x1dd5, 0x1dd6, 0x1dd7, 0x1dd8, 0x1dd9, 0x1dda, 0x1ddb, 0x1ddc, 0x1ddd, 0x1dde, 0x1ddf,
    0x1de0, 0x1de1, 0x1de2, 0x1de3, 0x1de4, 0x1de5, 0x1de6, 0x1dfe, 0x20d0, 0x20d1, 0x20d4, 0x20d5,
    0x20d6, 0x20d7, 0x20db, 0x20dc, 0x20e1, 0x20e7, 0x20e9, 0x20f0, 0x2cef, 0x2cf0, 0x2cf1, 0x2de0,
    0x2de1, 0x2de2, 0x2de3, 0x2de4, 0x2de5, 0x2de6, 0x2de7, 0x2de8, 0x2de9, 0x2dea, 0x2deb, 0x2dec,
    0x2ded, 0x2dee, 0x2def, 0x2df0, 0x2df1, 0x2df2, 0x2df3, 0x2df4, 0x2df5, 0x2df6, 0x2df7, 0x2df8,
    0x2df9, 0x2dfa, 0x2dfb, 0x2dfc, 0x2dfd, 0x2dfe, 0x2dff, 0xa66f, 0xa67c, 0xa67d, 0xa6f0, 0xa6f1,
    0xa8e0, 0xa8e1, 0xa8e2, 0xa8e3, 0xa8e4, 0xa8e5, 0xa8e6, 0xa8e7, 0xa8e8, 0xa8e9, 0xa8ea, 0xa8eb,
    0xa8ec, 0xa8ed, 0xa8ee, 0xa8ef, 0xa8f0, 0xa8f1, 0xaab0, 0xaab2, 0xaab3, 0xaab7, 0xaab8, 0xaabe,
    0xaabf, 0xaac1, 0xfe20, 0xfe21, 0xfe22, 0xfe23, 0xfe24, 0xfe25, 0xfe26, 0x10a0f, 0x10a38,
    0x1d185, 0x1d186, 0x1d187, 0x1d188, 0x1d189, 0x1d1aa, 0x1d1ab, 0x1d1ac, 0x1d1ad, 0x1d242,
    0x1d243, 0x1d244,
];

fn command(out: &mut String, tmux: bool, data: &str) {
    if tmux {
        out.push_str("\x1bPtmux;");
        for segment in data.split_inclusive('\x1b') {
            out.push_str(segment);
            if segment.ends_with('\x1b') {
                out.push('\x1b');
            }
        }
        out.push_str("\x1b\\");
    } else {
        out.push_str(data);
    }
}

pub(super) fn delete(id: u32, tmux: bool) -> String {
    let mut out = String::new();
    command(&mut out, tmux, &format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"));
    out
}

pub(super) fn kitty(id: u32, tmux: bool, pixels: &RgbaImage, cells: &mut Buffer) -> Option<String> {
    let cols = cells.area.width;
    let rows = cells.area.height;
    if usize::from(rows.max(cols)) > MARKS.len() {
        return None;
    }
    let [high, r, g, b] = id.to_be_bytes();
    let mut symbol = String::with_capacity(16);
    for (y, &row) in MARKS.iter().take(rows.into()).enumerate() {
        for (x, &col) in MARKS.iter().take(cols.into()).enumerate() {
            // Both coordinates must survive clipping, swaps and overlay holes: implicit
            // column increments would require an intact left neighbour.
            symbol.clear();
            symbol.push(PLACEHOLDER);
            for mark in [row, col, MARKS[usize::from(high)]] {
                symbol.push(char::from_u32(mark)?);
            }
            cells[(x as u16, y as u16)]
                .set_symbol(&symbol)
                .set_fg(Color::Rgb(r, g, b))
                .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
        }
    }
    let mut out = String::new();
    let mut chunk = String::with_capacity(4224);
    let blocks = pixels.as_raw().chunks(3072);
    let count = blocks.len();
    for (n, data) in blocks.enumerate() {
        chunk.clear();
        chunk.push_str("\x1b_Gq=2,");
        if n == 0 {
            write!(
                chunk,
                "a=T,U=1,t=d,i={id},f=32,s={},v={},c={cols},r={rows},",
                pixels.width(),
                pixels.height()
            )
            .unwrap();
        }
        write!(chunk, "m={};", u8::from(n + 1 < count)).unwrap();
        base64_simd::STANDARD.encode_append(data, &mut chunk);
        chunk.push_str("\x1b\\");
        command(&mut out, tmux, &chunk);
    }
    Some(out)
}

pub(super) fn raster(pixels: &RgbaImage, format: Format) -> Option<String> {
    let (w, h) = pixels.dimensions();
    let data = match format.protocol {
        GraphicsProtocol::Sixel => icy_sixel::sixel_encode(
            pixels.as_raw(),
            w as usize,
            h as usize,
            &icy_sixel::EncodeOptions::default(),
        )
        .ok()?,
        GraphicsProtocol::Iterm2 => {
            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
            let mut png = Vec::new();
            PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub)
                .write_image(pixels.as_raw(), w, h, image::ExtendedColorType::Rgba8)
                .ok()?;
            let mut data = format!(
                "\x1b]1337;File=inline=1;size={};width={w}px;height={h}px;doNotMoveCursor=1:",
                png.len()
            );
            base64_simd::STANDARD.encode_append(&png, &mut data);
            data.push('\x07');
            data
        }
        _ => return None,
    };
    let mut out = String::with_capacity(data.len() + 32);
    out.push_str("\x1b7");
    command(&mut out, format.tmux, &data);
    out.push_str("\x1b8");
    Some(out)
}
