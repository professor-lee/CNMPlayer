use image::{DynamicImage, imageops::FilterType};

pub(crate) fn decode_tile(bytes: &[u8]) -> Option<DynamicImage> {
    let image = image::load_from_memory(bytes).ok()?;
    Some(if image.width().max(image.height()) == 500 {
        image
    } else {
        image.thumbnail(500, 500)
    })
}

pub(crate) fn render_cover_ascii(img: &DynamicImage, width: u16, height: u16) -> String {
    let resized = img.resize_exact(
        width as u32,
        (height as u32).saturating_mul(2),
        FilterType::Triangle,
    );
    let gray = resized.into_luma8();
    let charset = ['⠀', '░', '▒', '▓', '█'];
    let mut out = String::with_capacity((usize::from(width) * 3 + 1) * usize::from(height));

    let target_h = (height as u32).saturating_mul(2);
    let w = width as u32;

    for y in (0..target_h).step_by(2) {
        for x in 0..w {
            let pixel = gray.get_pixel(x, y)[0];
            let idx = (pixel as usize) * (charset.len() - 1) / 255;
            out.push(charset[idx]);
        }
        out.push('\n');
    }

    out
}
