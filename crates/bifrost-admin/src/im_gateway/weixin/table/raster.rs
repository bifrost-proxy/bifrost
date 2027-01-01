//! Bounded, offline table rasterization. Missing glyphs fall back to Markdown.
use super::{
    layout::{Column, Line, Page, EM, LINE, PAD, SCALE},
    Alignment,
};
use ab_glyph::{point, Font, FontArc, GlyphId, PxScale};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder, Rgb, RgbImage};
use std::sync::OnceLock;

fn load_font(paths: &[&str]) -> Option<FontArc> {
    paths.iter().find_map(|path| {
        let file = std::fs::metadata(path).ok()?;
        if !file.is_file() || file.len() > 64 * 1024 * 1024 {
            return None;
        }
        FontArc::try_from_vec(std::fs::read(path).ok()?).ok()
    })
}

fn font_for(ch: char) -> Option<(&'static FontArc, GlyphId)> {
    static LATIN: OnceLock<Option<FontArc>> = OnceLock::new();
    static CJK: OnceLock<Option<FontArc>> = OnceLock::new();
    let latin = LATIN.get_or_init(|| {
        load_font(&[
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            r"C:\Windows\Fonts\arial.ttf",
        ])
    });
    let cjk = || {
        CJK.get_or_init(|| {
            load_font(&[
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/System/Library/Fonts/STHeiti Light.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                r"C:\Windows\Fonts\msyh.ttc",
                r"C:\Windows\Fonts\simsun.ttc",
            ])
        })
    };
    let find = |font: &'static FontArc| {
        let id = font.glyph_id(ch);
        (id.0 != 0).then_some((font, id))
    };
    latin
        .as_ref()
        .and_then(find)
        .or_else(|| cjk().as_ref().and_then(find))
}

#[derive(Clone)]
pub(super) struct Letter {
    font: &'static FontArc,
    id: GlyphId,
    pub advance: f32,
    pub break_after: bool,
    scale: PxScale,
}

impl Letter {
    pub fn new(ch: char) -> Option<Self> {
        Self::sized(ch, EM)
    }

    pub(super) fn sized(ch: char, size: u32) -> Option<Self> {
        let (font, id) = font_for(ch)?;
        let factor = size as f32 / font.units_per_em()?;
        Some(Self {
            font,
            id,
            advance: font.h_advance_unscaled(id) * factor,
            break_after: ch.is_whitespace() || "，。；、：".contains(ch),
            scale: PxScale::from(font.height_unscaled() * factor * SCALE as f32),
        })
    }

    pub(super) fn draw(&self, image: &mut RgbImage, x: f32, y: u32, color: [u8; 3]) {
        let glyph = self
            .id
            .with_scale_and_position(self.scale, point(x * SCALE as f32, (y * SCALE) as f32));
        if let Some(outline) = self.font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|dx, dy, alpha| {
                let px = bounds.min.x as i32 + dx as i32;
                let py = bounds.min.y as i32 + dy as i32;
                if let Some(pixel) = image.get_pixel_mut_checked(px as u32, py as u32) {
                    for (dest, src) in pixel.0.iter_mut().zip(color) {
                        *dest = (f32::from(*dest) * (1.0 - alpha) + f32::from(src) * alpha) as u8;
                    }
                }
            });
        }
    }
}

const RULE: [u8; 3] = [210, 225, 228];

pub(super) fn fill(image: &mut RgbImage, y: u32, height: u32, color: [u8; 3]) {
    let width = image.width() as usize;
    let from = (y * SCALE) as usize * width;
    let count = (height * SCALE) as usize * width;
    // Reuse one solid scanline for the entire stripe.
    let pixels: &mut [u8] = image.as_mut();
    pixels[from * 3..(from + width) * 3]
        .as_chunks_mut::<3>()
        .0
        .fill(color);
    for offset in (width..count).step_by(width) {
        pixels.copy_within(from * 3..(from + width) * 3, (from + offset) * 3);
    }
}

pub(super) fn render(page: &Page, number: usize, total: usize) -> Option<Vec<u8>> {
    let height = page.height + if total > 1 { LINE } else { 0 };
    let mut image = RgbImage::new(page.width * SCALE, height * SCALE);
    paint(&mut image, page, 0, number, total)?;
    encode(&image)
}

pub(super) fn paint_cell(
    image: &mut RgbImage,
    cell: &[Line],
    col: &Column,
    x: u32,
    center: u32,
    color: [u8; 3],
    weight: f32,
) {
    let w = col.width;
    let mut baseline = center + 29 - cell.len() as u32 * LINE / 2;
    for (letters, used) in cell {
        let mut pos = x as f32
            + match col.align {
                Alignment::Left => PAD as f32,
                Alignment::Center => (w as f32 - used) / 2.,
                Alignment::Right => (w - PAD) as f32 - used,
            };
        for letter in letters {
            letter.draw(image, pos, baseline, color);

            letter.draw(image, pos + weight, baseline, color);
            pos += letter.advance;
        }
        baseline += LINE;
    }
}

fn paint(image: &mut RgbImage, page: &Page, mut y: u32, number: usize, total: usize) -> Option<()> {
    for (i, row) in std::iter::once(page.header.as_ref())
        .chain(&page.rows)
        .enumerate()
    {
        let bg = match i {
            0 => [18, 57, 74],
            n if n % 2 == 0 => [237, 245, 246],
            _ => [255, 255, 255],
        };
        let color = if i == 0 {
            [255, 255, 255]
        } else {
            [13, 36, 50]
        };
        let h = row.height;
        fill(image, y, h, bg);
        let mut x = 0;
        for (cell, col) in row.cells.iter().zip(&page.columns) {
            let w = col.width;
            paint_cell(
                image,
                cell,
                col,
                x,
                y + h / 2,
                color,
                if i == 0 { 1.0 } else { 0.55 },
            );
            x += w;
            if x < page.width {
                let rule = Rgb(if i == 0 { [55, 94, 109] } else { RULE });
                for py in y * SCALE..(y + h) * SCALE {
                    for dx in 0..SCALE {
                        image.put_pixel(x * SCALE + dx, py, rule);
                    }
                }
            }
        }
        y += h;
        fill(image, y - 1, 1, if i == 0 { [26, 162, 148] } else { RULE });
    }
    if total > 1 {
        fill(image, y, LINE, [237, 245, 246]);
        let mut x = PAD as f32;
        for ch in format!("{number}/{total}").chars() {
            let letter = Letter::new(ch)?;
            letter.draw(image, x, y + 29, [33, 76, 86]);
            x += letter.advance;
        }
    }
    Some(())
}

pub(super) fn encode(image: &RgbImage) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Level(1), FilterType::NoFilter)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(bytes)
}
