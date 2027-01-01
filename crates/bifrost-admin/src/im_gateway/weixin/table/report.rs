//! Compose a measured report header with the same paginated table used by Weixin.
use super::{
    layout::{paginate_with_banner, wrap, Line, LINE, PREVIEW, SCALE},
    raster::{encode, fill, paint, Letter},
    Alignment, Table,
};
use crate::im_gateway::view_preview::{Chart, Component, Report};
use image::{Rgb, RgbImage};

const INK: [u8; 3] = [18, 57, 74];
const TEAL: [u8; 3] = [9, 124, 116];
const MUTED: [u8; 3] = [71, 99, 111];
const PAPER: [u8; 3] = [255, 255, 255];
const MARGIN: u32 = 32;
const INNER: u32 = PREVIEW - 2 * MARGIN;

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
    metric_band: Option<(u32, u32)>,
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
        let brand = if letters("演示数据", 22).is_some() {
            "BIFROST    /    演示数据"
        } else {
            "BIFROST    /    DEMO"
        };
        let mut y = b.paragraph(brand, MARGIN, 22, INNER, 22, TEAL)?;
        y = b.paragraph(&report.summary.title, MARGIN, y + 8, INNER, 44, INK)?;
        y = b.paragraph(&report.summary.body, MARGIN, y + 4, INNER, 27, MUTED)? + 18;
        for part in &report.components {
            match part {
                Component::Table(_) => {
                    b.table_top = y;
                    y += table_height;
                }
                Component::Metrics { items } => {
                    let top = y;
                    let width = INNER / items.len() as u32;
                    let mut bottom = top;
                    for (i, m) in items.iter().enumerate() {
                        let x = MARGIN + width * i as u32;
                        let next = b.paragraph(&m.label, x, top + 16, width - 8, 24, MUTED)?;
                        bottom =
                            bottom.max(b.paragraph(&m.value, x, next + 2, width - 8, 39, TEAL)?);
                    }
                    y = bottom + 12;
                    b.metric_band = Some((top, y - top));
                }
                Component::Chart(c) => {
                    y = b.paragraph(&c.title, MARGIN, y + 20, INNER, 28, INK)?;
                    b.chart_top = Some(y + 48);
                    let pts = points(c, y + 48);
                    let ticks = c.ticks();
                    let offset = if c.values.iter().any(|v| *v < 0) {
                        20
                    } else {
                        0
                    };
                    if c.values.iter().any(|v| *v < 0) {
                        b.paragraph("0", 10, ordinate(c, y + 48, 0) - 14, 30, 22, MUTED)?;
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
                }
            }
        }
        if !report.choices.is_empty() {
            let labels = report
                .choices
                .iter()
                .map(|c| c.label)
                .collect::<Vec<_>>()
                .join("   /   ");
            y = b.paragraph(
                &format!("模拟回复    {labels}"),
                MARGIN,
                y + 20,
                INNER,
                28,
                INK,
            )? + 12;
        }
        if y - table_height > 2000 {
            return None;
        }
        b.height = y;
        Some(b)
    }

    fn draw(&self, img: &mut RgbImage, report: &Report) {
        fill(img, 0, 6, TEAL);
        if let Some((top, h)) = self.metric_band {
            fill(img, top, h, [232, 246, 242]);
        }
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
        for t in &self.text {
            let mut x = t.x as f32;
            for g in &t.line.0 {
                g.draw(img, x, t.y, t.color);
                g.draw(img, x + if t.size > 30 { 1.3 } else { 0.45 }, t.y, t.color);
                x += g.advance;
            }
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
                64 + (PREVIEW - 128) * i as u32 / (c.values.len() - 1) as u32,
                ordinate(c, top, *v),
            )
        })
        .collect()
}

fn plot(img: &mut RgbImage, c: &Chart, top: u32) {
    let pts = points(c, top);
    let pixel = |img: &mut RgbImage, x, y, color| img.put_pixel(x, y, Rgb(color));
    for i in 0..=4 {
        for x in MARGIN * SCALE..(PREVIEW - MARGIN) * SCALE {
            for d in 0..SCALE {
                pixel(img, x, (top + 40 * i) * SCALE + d, [223, 235, 234]);
            }
        }
    }
    let signed = c.values.iter().any(|v| *v < 0);
    if signed {
        let zero = ordinate(c, top, 0) * SCALE;
        for x in MARGIN * SCALE..(PREVIEW - MARGIN) * SCALE {
            for d in 0..2 * SCALE {
                pixel(img, x, zero + d, MUTED);
            }
        }
    }
    for pair in pts.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let dx = (x1 - x0) * SCALE;
        for d in 0..dx {
            let y = (y0 * (dx - d) + y1 * d) * SCALE / dx;
            if !signed {
                for h in y..(top + 160) * SCALE {
                    pixel(img, x0 * SCALE + d, h, [222, 244, 238]);
                }
            }
            for h in y - 3 * SCALE..y + 3 * SCALE {
                pixel(img, x0 * SCALE + d, h, TEAL);
            }
        }
    }
    for (x, y) in pts {
        let r = 9 * SCALE;
        for dx in 0..=2 * r {
            for dy in 0..=2 * r {
                let d = dx.abs_diff(r).pow(2) + dy.abs_diff(r).pow(2);
                if d <= r * r {
                    pixel(
                        img,
                        x * SCALE + dx - r,
                        y * SCALE + dy - r,
                        if d < 16 * SCALE * SCALE { PAPER } else { TEAL },
                    );
                }
            }
        }
    }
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
        let mut img = RgbImage::from_pixel(PREVIEW * SCALE, h * SCALE, Rgb(PAPER));
        let page_layout = Banner::measure(report, h - banner.height)?;
        page_layout.draw(&mut img, report);
        if let Some(page) = pages.get(index) {
            paint(
                &mut img,
                page,
                page_layout.table_top,
                index + 1,
                pages.len(),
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
