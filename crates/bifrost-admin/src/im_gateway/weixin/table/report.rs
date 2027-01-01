//! Compose a measured report header with the same paginated table used by Weixin.
pub(in crate::im_gateway) mod tree;
use super::{
    layout::{paginate_with_banner, wrap, Line, Page, LINE, PREVIEW, REPORT_INSET, SCALE},
    raster::{encode, paint_cell, Letter},
    Alignment, Table,
};
use crate::im_gateway::view_preview::{Chart, Component, Report};
use image::{Rgb, RgbImage};

type Color = [u8; 3];
const INK: Color = [29, 46, 76];
const BLUE: Color = [65, 101, 230];
const MINT: Color = [12, 135, 117];
const MUTED: Color = [84, 103, 133];
const MIST: Color = [242, 246, 253];
const PAPER: Color = [255; 3];
const MARGIN: u32 = 48;
const INNER: u32 = PREVIEW - 2 * MARGIN;

fn blend(base: Color, ink: Color, opacity: f32) -> Color {
    std::array::from_fn(|i| {
        (base[i] as f32 + (ink[i] as f32 - base[i] as f32) * opacity).round() as u8
    })
}

// Horizontal runs keep the cost proportional to the card area even on long pages.
fn rounded(img: &mut RgbImage, rect: [u32; 4], radius: u32, color: Color) {
    let [x, y, w, h] = rect.map(|n| n * SCALE);
    let r = (radius * SCALE).min(h / 2).min(w / 2);
    let stride = img.width() as usize;
    let bytes: &mut [u8] = img.as_mut();
    let pixels = bytes.as_chunks_mut::<3>().0;
    for row in 0..h {
        let d = r.saturating_sub(row.min(h - 1 - row));
        let cut = r - (r * r - d * d).isqrt();
        let offset = (row + y) as usize * stride + x as usize;
        pixels[offset + cut as usize..offset + (w - cut) as usize].fill(color);
    }
}

fn accent(value: &str) -> Color {
    match value.chars().next() {
        Some('+') => MINT,
        Some('−' | '-') => [170, 80, 64],
        _ => BLUE,
    }
}

struct Text {
    x: u32,
    y: u32,
    size: u32,
    color: [u8; 3],
    line: Line,
}

#[derive(Default)]
struct Banner {
    text: Vec<Text>,
    panels: Vec<([u32; 4], Color)>,
    chart_top: Option<u32>,
    table_top: u32,
    height: u32,
}

fn letters(text: &str, size: u32) -> Option<Vec<Letter>> {
    text.chars().map(|ch| Letter::sized(ch, size)).collect()
}

impl Banner {
    fn paragraph(
        &mut self,
        text: &str,
        x: u32,
        mut y: u32,
        width: u32,
        size: u32,
        color: [u8; 3],
    ) -> Option<u32> {
        for line in wrap(letters(text, size)?, width) {
            self.text.push(Text {
                x,
                y: y + size,
                size,
                color,
                line,
            });
            y += size + 12;
        }
        Some(y)
    }

    fn measure(report: &Report, table_height: u32) -> Option<Self> {
        let mut b = Self::default();
        let brand = if letters("演示数据", 21).is_some() {
            "BIFROST    /    演示数据"
        } else {
            "BIFROST    /    DEMO"
        };
        let mut y = b.paragraph(brand, MARGIN + 48, 32, INNER - 48, 21, BLUE)?;
        y = b.paragraph(&report.summary.title, MARGIN, y + 14, INNER, 45, INK)?;
        y = b.paragraph(&report.summary.body, MARGIN, y + 8, INNER, 26, MUTED)? + 16;
        for part in &report.components {
            let top = y;
            match part {
                Component::Table(_) => {
                    b.table_top = y + 8;
                    y += table_height + 16;
                    b.panels.push(([20, top, PREVIEW - 40, y - top], PAPER));
                }
                Component::Metrics { items } => {
                    let count = items.len() as u32;
                    let width = (PREVIEW - 40 + 12) / count;
                    for (i, m) in items.iter().enumerate() {
                        let x = 20 + width * i as u32 + 24;
                        let next = b.paragraph(&m.label, x, top + 20, width - 60, 24, MUTED)?;
                        y = y.max(
                            b.paragraph(&m.value, x, next + 4, width - 60, 40, accent(&m.value))?
                                + 14,
                        );
                    }
                    for i in 0..count {
                        b.panels
                            .push(([20 + width * i, top, width - 12, y - top], PAPER));
                    }
                }
                Component::Chart(c) => {
                    y = b.paragraph(&c.title, MARGIN, y + 24, INNER, 28, INK)?;
                    b.chart_top = Some(y + 48);
                    let pts = points(c, y + 48);
                    let ticks = c.ticks();
                    let offset = if c.values.iter().any(|v| *v < 0) {
                        20
                    } else {
                        0
                    };
                    if c.values.iter().any(|v| *v < 0) {
                        b.paragraph("0", 31, ordinate(c, y + 48, 0) - 14, 30, 22, MUTED)?;
                    }
                    for (i, (x, py)) in pts.iter().copied().enumerate() {
                        if ticks[i].is_empty() {
                            continue;
                        }
                        let value = c.values[i].to_string();
                        let labels = std::iter::once((
                            value.as_str(),
                            if c.values[i] < 0 { py + 32 } else { py - 16 },
                        ))
                        .chain(
                            ticks[i]
                                .lines()
                                .enumerate()
                                .map(|(j, label)| (label, y + 258 + offset + j as u32 * 28)),
                        );
                        for (label, baseline) in labels {
                            let chars = letters(label, 22)?;
                            let w: f32 = chars.iter().map(|g| g.advance).sum();
                            if w > 110.5 {
                                return None;
                            }
                            b.text.push(Text {
                                x: x - w as u32 / 2,
                                y: baseline,
                                size: 22,
                                color: MUTED,
                                line: (chars, w),
                            });
                        }
                    }
                    y += offset
                        + if ticks.iter().any(|s| s.contains('\n')) {
                            308
                        } else {
                            280
                        };
                    b.panels.push(([20, top, PREVIEW - 40, y - top], PAPER));
                }
            }
            y += 16;
        }
        // Approval prompts are text, so a local decision cannot leave a stale request on the image.
        y += 8;
        if y - table_height > 2000 {
            return None;
        }
        b.height = y;
        Some(b)
    }

    fn draw(&self, img: &mut RgbImage, report: &Report) {
        self.draw_layers(img, Some(report));
    }
    fn draw_layers(&self, img: &mut RgbImage, report: Option<&Report>) {
        for (rect, color) in &self.panels {
            rounded(img, *rect, 24, *color);
        }
        if let Some(r) = report {
            for (i, h) in [14, 26, 20].into_iter().enumerate() {
                rounded(
                    img,
                    [MARGIN + i as u32 * 12, 56 - h, 8, h],
                    4,
                    [BLUE, BLUE, [76, 192, 170]][i],
                );
            }
            self.draw_plot(img, r)
        }
        for t in &self.text {
            let mut x = t.x as f32;
            for g in &t.line.0 {
                g.draw(img, x, t.y, t.color);
                g.draw(img, x + if t.size > 30 { 1.05 } else { 0.25 }, t.y, t.color);
                x += g.advance;
            }
        }
    }
    fn draw_plot(&self, img: &mut RgbImage, report: &Report) {
        if let (Some(chart), Some(top)) = (
            report.components.iter().find_map(|part| {
                if let Component::Chart(c) = part {
                    Some(c)
                } else {
                    None
                }
            }),
            self.chart_top,
        ) {
            plot(img, chart, top);
        }
    }
}

fn ordinate(c: &Chart, top: u32, value: i32) -> u32 {
    let high = (*c.values.iter().max().unwrap()).max(0);
    let low = (*c.values.iter().min().unwrap()).min(0);
    top + 160 * (high - value) as u32 / (high - low).max(1) as u32
}

fn points(c: &Chart, top: u32) -> Vec<(u32, u32)> {
    c.values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                88 + (PREVIEW - 176) * i as u32 / (c.values.len() - 1) as u32,
                ordinate(c, top, *v),
            )
        })
        .collect()
}

fn plot(img: &mut RgbImage, c: &Chart, top: u32) {
    let pts = points(c, top);
    let signed = c.values.iter().any(|v| *v < 0);
    for i in 0..=4 {
        rounded(img, [MARGIN, top + 40 * i, INNER, 1], 0, [234, 239, 248]);
    }
    if signed {
        rounded(
            img,
            [MARGIN, ordinate(c, top, 0), INNER, 2],
            0,
            [145, 161, 188],
        );
    }
    // Coverage across the edge of a straight segment. Do not spline or smooth
    // the actual series: every vertex is the supplied sample at its own x.
    let scale = SCALE as f32;
    let bottom = (top + 160) * SCALE;
    for pair in pts.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let slope = (y1 as f32 - y0 as f32) / (x1 - x0) as f32;
        let normal = 1.0_f32.hypot(slope);
        let radius = 2.0 * scale;
        let reach = (radius * normal).ceil() + 1.;
        for x in x0 * SCALE..x1 * SCALE {
            let y = y0 as f32 * scale + (x - x0 * SCALE) as f32 * slope;
            if !signed {
                for h in y.ceil() as u32..bottom {
                    let opacity = 0.16 * (bottom - h) as f32 / (160. * scale);
                    let px = img.get_pixel_mut(x, h);
                    px.0 = blend(px.0, BLUE, opacity);
                }
            }
            for h in (y - reach) as u32..=(y + reach) as u32 {
                let opacity = (radius + 0.5 - (h as f32 - y).abs() / normal).clamp(0., 1.);
                let px = img.get_pixel_mut(x, h);
                px.0 = blend(px.0, BLUE, opacity);
            }
        }
    }
    for (x, y) in pts {
        let r = 8 * SCALE;
        for dx in 0..=2 * r {
            for dy in 0..=2 * r {
                let d = (dx.abs_diff(r) as f32).hypot(dy.abs_diff(r) as f32);
                let p = img.get_pixel_mut(x * SCALE + dx - r, y * SCALE + dy - r);
                p.0 = blend(p.0, PAPER, (7. * scale + 0.5 - d).clamp(0., 1.));
                p.0 = blend(p.0, BLUE, (4.5 * scale + 0.5 - d).clamp(0., 1.));
            }
        }
    }
}

fn table_card(
    img: &mut RgbImage,
    page: &Page,
    mut y: u32,
    number: usize,
    total: usize,
    tree_layout: bool,
) -> Option<()> {
    for (i, row) in std::iter::once(page.header.as_ref())
        .chain(&page.rows)
        .enumerate()
    {
        if i == 0 && tree_layout {
            rounded(
                img,
                [MARGIN, y + row.height - 1, INNER, 2],
                0,
                [220, 226, 233],
            );
        } else if i == 0 {
            rounded(
                img,
                [REPORT_INSET - 10, y + 4, page.width + 20, row.height - 8],
                14,
                [242, 246, 254],
            );
        } else if i > 1 {
            rounded(img, [MARGIN, y, INNER, 1], 0, [230, 236, 246]);
        }
        let mut x = REPORT_INSET;
        for (cell, col) in row.cells.iter().zip(&page.columns) {
            paint_cell(
                img,
                cell,
                col,
                x,
                if tree_layout {
                    y + 13 + cell.len() as u32 * LINE / 2
                } else {
                    y + row.height / 2
                },
                match (tree_layout, i == 0) {
                    (true, true) => tree::SECONDARY,
                    (true, false) => tree::PRIMARY,
                    (false, true) => MUTED,
                    (false, false) => INK,
                },
                if i == 0 { 0.4 } else { 0.2 },
            );
            x += col.width;
        }
        y += row.height;
    }
    if total > 1 {
        let label = format!("{number}  /  {total}");
        let mut x = MARGIN as f32;
        for letter in letters(&label, 22)? {
            letter.draw(img, x, y + 32, MUTED);
            x += letter.advance;
        }
    }
    Some(())
}

pub(in crate::im_gateway) fn render_report(
    report: &Report,
    limit: usize,
    max_bytes: usize,
) -> Option<Vec<Vec<u8>>> {
    let banner = Banner::measure(report, 0)?;
    let pages = if let Some(grid) = report.components.iter().find_map(|part| {
        if let Component::Table(t) = part {
            Some(t)
        } else {
            None
        }
    }) {
        let mut rows = vec![grid.columns.clone()];
        rows.extend(grid.rows.clone());
        let mut align = vec![Alignment::Right; grid.columns.len()];
        align[0] = Alignment::Left;
        if grid.rows.is_empty() {
            let mut row = vec![String::new(); align.len()];
            row[0] = "暂无记录".into();
            rows.push(row);
        }
        paginate_with_banner(&Table { rows, align }, limit, banner.height)?
    } else {
        vec![]
    };
    let mut remaining = 12 * 1024 * 1024usize;
    let mut images = Vec::new();
    for index in 0..pages.len().max(1) {
        let h = banner.height
            + pages.get(index).map_or(0, |p| p.height)
            + if pages.len() > 1 { LINE } else { 0 };
        let mut img = RgbImage::from_pixel(PREVIEW * SCALE, h * SCALE, Rgb(MIST));
        let page_layout = Banner::measure(report, h - banner.height)?;
        page_layout.draw(&mut img, report);
        if let Some(page) = pages.get(index) {
            table_card(
                &mut img,
                page,
                page_layout.table_top,
                index + 1,
                pages.len(),
                false,
            )?;
        }
        let png = encode(&img)?;
        remaining = remaining.checked_sub(png.len())?;
        if png.len() > max_bytes {
            return None;
        }
        images.push(png);
    }
    Some(images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_preview_plot_hits_exact_vertices_and_does_not_fill_signed_area() {
        let mut trend = Chart {
            title: "Net".into(),
            labels: vec!["A".into(), "B".into(), "C".into()],
            values: vec![-999999, 0, 999999],
        };
        assert_eq!(points(&trend, 20), [(88, 180), (364, 100), (640, 20)]);
        let render = |chart: &Chart| {
            let mut img = RgbImage::from_pixel(PREVIEW * SCALE, 210 * SCALE, Rgb(PAPER));
            plot(&mut img, chart, 20);
            img
        };
        let img = render(&trend);
        for (x, y) in points(&trend, 20) {
            assert_eq!(img.get_pixel(x * SCALE, y * SCALE).0, BLUE);
        }
        assert_eq!(img.get_pixel(250 * SCALE, 100 * SCALE).0, [145, 161, 188]);
        assert_eq!(img.get_pixel(450 * SCALE, 110 * SCALE).0, PAPER);
        trend.values = vec![0, 999999, 0];
        let img = render(&trend);
        let tone = |y| img.get_pixel(364 * SCALE, y * SCALE).0[0];
        assert!(tone(50) < tone(150) && tone(150) < 255);
        trend.values = (0..12)
            .map(|i| if i % 2 == 0 { 999999 } else { -999999 })
            .collect();
        render(&trend);
    }
}
