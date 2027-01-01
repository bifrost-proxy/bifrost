//! Bounded, offline table rasterization. Missing glyphs fall back to Markdown.
use super::{Alignment, Table};
use ab_glyph::{point, Font, FontArc, GlyphId, PxScale};
use image::{ImageEncoder, Rgb, RgbImage};
use std::sync::OnceLock;

const EM: f32 = 30.0;
const LINE: u32 = 44;
const PAD: u32 = 20;
const MAX_WIDTH: u32 = 1800;
const MAX_HEIGHT: u32 = 3200;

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

struct Letter {
    font: &'static FontArc,
    id: GlyphId,
    advance: f32,
    break_after: bool,
    scale: PxScale,
}

impl Letter {
    fn new(ch: char) -> Option<Self> {
        let (font, id) = font_for(ch)?;
        let factor = EM / font.units_per_em()?;
        Some(Self {
            font,
            id,
            advance: font.h_advance_unscaled(id) * factor,
            break_after: ch.is_whitespace() || "，。；、：".contains(ch),
            scale: PxScale::from(font.height_unscaled() * factor),
        })
    }

    fn draw(&self, image: &mut RgbImage, x: f32, y: u32, color: [u8; 3]) {
        let glyph = self
            .id
            .with_scale_and_position(self.scale, point(x, y as f32));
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

type Line = (Vec<Letter>, f32);

fn wrap(letters: Vec<Letter>, width: u32) -> Vec<Line> {
    let mut lines = vec![];
    let mut line: Vec<Letter> = Vec::new();
    let mut used = 0.0;
    for letter in letters {
        if !line.is_empty() && used + letter.advance > width as f32 {
            let split = line
                .iter()
                .rposition(|l| l.break_after)
                .map(|i| i + 1)
                .filter(|&i| i * 3 >= line.len())
                .unwrap_or(line.len());
            let tail = line.split_off(split);
            let carry: f32 = tail.iter().map(|l| l.advance).sum();
            lines.push((line, used - carry));
            line = tail;
            used = carry;
        }
        used += letter.advance;
        line.push(letter);
    }
    lines.push((line, used));
    lines
}

pub(super) fn render(table: &Table) -> Option<Vec<u8>> {
    let cols = table.align.len();
    let mut widths = vec![118; cols];
    let mut rows = Vec::new();
    for row in &table.rows {
        let mut cells = Vec::new();
        for (cell, width) in row.iter().zip(&mut widths) {
            let letters = cell.chars().map(Letter::new).collect::<Option<Vec<_>>>()?;
            let natural: f32 = letters.iter().map(|l| l.advance).sum();
            *width = (*width).max(natural.ceil() as u32 + 2 * PAD);
            cells.push(letters);
        }
        rows.push(cells);
    }
    // Keep compact columns at their measured width. Share the rest among
    // the longer columns so one long description cannot squeeze out numbers.
    let mut cap = 560;
    while widths.iter().map(|&w| w.min(cap)).sum::<u32>() > MAX_WIDTH {
        cap -= 4;
    }
    widths.iter_mut().for_each(|w| *w = (*w).min(cap));
    let width = widths.iter().sum();
    let mut height = 0;
    let mut layout = Vec::new();
    for row in rows {
        let lines: Vec<_> = row
            .into_iter()
            .zip(&widths)
            .map(|(letters, w)| wrap(letters, w - 2 * PAD))
            .collect();
        let h = LINE * lines.iter().map(Vec::len).max()? as u32 + 28;
        height += h;
        if height > MAX_HEIGHT {
            return None;
        }
        layout.push((lines, h));
    }
    let mut image = RgbImage::new(width, height);
    let mut y = 0;
    for (i, (row, h)) in layout.iter().enumerate() {
        let bg = match i {
            0 => [22, 60, 77],
            n if n % 2 == 0 => [237, 245, 246],
            _ => [255, 255, 255],
        };
        let color = if i == 0 {
            [255, 255, 255]
        } else {
            [22, 45, 59]
        };
        for py in y..y + h {
            for px in 0..width {
                image.put_pixel(px, py, Rgb(bg));
            }
        }
        let mut x = 0;
        for ((cell, w), align) in row.iter().zip(&widths).zip(&table.align) {
            let mut baseline = y + (h - cell.len() as u32 * LINE) / 2 + 33;
            for (letters, used) in cell {
                let mut pos = x as f32
                    + match align {
                        Alignment::Left => PAD as f32,
                        Alignment::Center => (*w as f32 - used) / 2.,
                        Alignment::Right => (w - PAD) as f32 - used,
                    };
                for letter in letters {
                    letter.draw(&mut image, pos, baseline, color);
                    if i == 0 {
                        letter.draw(&mut image, pos + 0.8, baseline, color);
                    }
                    pos += letter.advance;
                }
                baseline += LINE;
            }
            x += w;
            if x < width {
                for py in y..y + h {
                    image.put_pixel(
                        x,
                        py,
                        Rgb(if i == 0 {
                            [55, 94, 109]
                        } else {
                            [211, 227, 229]
                        }),
                    );
                }
            }
        }
        y += h;
        for px in 0..width {
            image.put_pixel(
                px,
                y - 1,
                Rgb(if i == 0 {
                    [26, 162, 148]
                } else {
                    [211, 227, 229]
                }),
            );
        }
    }
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            image.as_raw(),
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(bytes)
}
