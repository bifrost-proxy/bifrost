//! Flow layout for display nodes. Interaction nodes never paint simulated controls.
mod plot;
use super::*;
use crate::im_gateway::view_preview::tree::{
    Asset, Kind, Layout, Node, Plot, Style, Tree, Variant,
};
type Draw<T> = Result<T, &'static str>;

const HEIGHT: u32 = 2460;
const COLORS: [Color; 12] = [
    BLUE,
    MINT,
    [154, 103, 230],
    [226, 135, 56],
    [72, 170, 212],
    [214, 97, 126],
    [70, 135, 155],
    [219, 168, 68],
    [111, 125, 221],
    [93, 178, 127],
    [175, 103, 154],
    [147, 128, 93],
];

#[derive(Default)]
struct Sheet<'a> {
    b: Banner,
    tables: Vec<(u32, Page)>,
    plots: Vec<(u32, &'a Plot)>,
    pictures: Vec<(u32, Asset)>,
}
struct Flow<'a> {
    pages: Vec<Sheet<'a>>,
    max: usize,
    title: &'a str,
}
impl<'a> Flow<'a> {
    fn room(&mut self, needed: u32) -> Draw<&mut Sheet<'a>> {
        if self
            .pages
            .last()
            .is_none_or(|s| s.b.height + needed + 64 > HEIGHT)
        {
            if self.pages.len() >= self.max {
                return Err("page_limit");
            }
            let mut page = Sheet::default();
            let y = page
                .b
                .paragraph(
                    "BIFROST    /    PREVIEW",
                    MARGIN + 48,
                    32,
                    INNER - 48,
                    21,
                    BLUE,
                )
                .ok_or("missing_glyph")?;
            page.b.height = page
                .b
                .paragraph(self.title, MARGIN, y + 12, INNER, 40, INK)
                .ok_or("missing_glyph")?
                + 18;
            self.pages.push(page)
        }
        self.pages
            .last_mut()
            .filter(|s| s.b.height + needed + 64 <= HEIGHT)
            .ok_or("component_too_tall")
    }
    fn text(&mut self, text: &str, style: Style) -> Draw<()> {
        let (size, color) = match style {
            Style::Title | Style::Metric => (36, INK),
            Style::Heading | Style::Strong => (30, INK),
            Style::Muted | Style::Strike => (24, MUTED),
            Style::Error => (26, [170, 67, 64]),
            Style::Success => (26, MINT),
            Style::Info | Style::Tag => (26, BLUE),
            Style::Warning => (26, [164, 93, 22]),
            Style::Code => (23, INK),
            _ => (26, INK),
        };
        for line in text.lines() {
            let rich = style == Style::Markdown;
            let plain = if rich {
                line.replace("**", "")
            } else {
                line.to_string()
            };
            let size = if rich && line.starts_with("**") {
                30
            } else {
                size
            };
            let lines = wrap(letters(&plain, size).ok_or("missing_glyph")?, INNER);
            for chunk in lines.chunks(13) {
                let height = 32 + chunk.len() as u32 * (size + 12);
                let b = &mut self.room(height + 12)?.b;
                let top = b.height;
                b.panels.push(([20, top, PREVIEW - 40, height], PAPER));
                for (i, line) in chunk.iter().enumerate() {
                    let y = top + 14 + size + (size + 12) * i as u32;
                    if style == Style::Strike {
                        b.panels
                            .push(([MARGIN, y - size / 3, line.1 as u32, 2], color))
                    }
                    b.text.push(Text {
                        x: MARGIN,
                        y,
                        size,
                        color,
                        line: line.clone(),
                    })
                }
                b.height += height + 12;
            }
        }
        Ok(())
    }
    fn add(&mut self, n: &'a Node) -> Draw<()> {
        match n {
            Node::Question(_) => (),
            Node::Group {
                title,
                children,
                layout,
                active,
            } => {
                if !title.is_empty() {
                    self.text(title, Style::Heading)?
                }
                for (i, c) in children.iter().enumerate() {
                    if matches!(layout, Layout::Tabs | Layout::Carousel | Layout::Accordion)
                        && i != *active
                    {
                        continue;
                    }
                    self.add(c)?
                }
            }
            Node::Text { text, style } => self.text(text, *style)?,
            Node::Rule {} => {
                let b = &mut self.room(24)?.b;
                b.panels
                    .push(([MARGIN, b.height + 5, INNER, 2], [210, 223, 240]));
                b.height += 24;
            }
            Node::Metrics { items } => {
                let b = &mut self.room(360)?.b;
                let top = b.height;
                let width = (PREVIEW - 28) / items.len() as u32;
                let mut end = top;
                for (i, m) in items.iter().enumerate() {
                    let x = 40 + i as u32 * width;
                    let y = b
                        .paragraph(&m.label, x, top + 16, width - 52, 23, MUTED)
                        .ok_or("missing_glyph")?;
                    end = end.max(
                        b.paragraph(&m.value, x, y + 6, width - 52, 34, accent(&m.value))
                            .ok_or("missing_glyph")?
                            + 12,
                    );
                }
                for i in 0..items.len() as u32 {
                    b.panels
                        .push(([20 + i * width, top, width - 12, end - top], PAPER))
                }
                b.height = end + 16;
            }
            Node::Picture { asset, alt } => {
                let sheet = self.room(480)?;
                let top = sheet.b.height;
                sheet.pictures.push((top, *asset));
                sheet.b.height = sheet
                    .b
                    .paragraph(alt, MARGIN, top + 350, INNER, 22, MUTED)
                    .ok_or("missing_glyph")?
                    + 16;
            }
            Node::Table(grid) => {
                let mut rows = vec![grid.columns.clone()];
                rows.extend(grid.rows.clone());
                let mut align = vec![Alignment::Right; grid.columns.len()];
                align[0] = Alignment::Left;
                if grid.rows.is_empty() {
                    let mut row = vec![String::new(); align.len()];
                    row[0] = "暂无记录".into();
                    rows.push(row)
                }
                for page in paginate_with_banner(&Table { rows, align }, self.max, 430)
                    .ok_or("table_limit")?
                {
                    let sheet = self.room(page.height + 32)?;
                    let top = sheet.b.height;
                    sheet
                        .b
                        .panels
                        .push(([20, top, PREVIEW - 40, page.height + 16], PAPER));
                    sheet.b.height += page.height + 32;
                    sheet.tables.push((top + 8, page))
                }
            }
            Node::Plot(p) => {
                let mut card = Banner::default();
                let y = if p.title == self.title {
                    16
                } else {
                    card.paragraph(&p.title, MARGIN, 20, INNER, 29, INK)
                        .ok_or("missing_glyph")?
                };
                let start = y + 24;
                let mut y = start
                    + if p.kind == Kind::SingleStackedBar {
                        96
                    } else {
                        337
                    };
                if !p.x_label.is_empty() || !p.y_label.is_empty() {
                    y = card
                        .paragraph(
                            &format!("{}    {}", p.x_label, p.y_label),
                            MARGIN,
                            y,
                            INNER,
                            22,
                            MUTED,
                        )
                        .ok_or("missing_glyph")?
                        + 6
                }
                if p.slices() {
                    for (i, l) in p.labels.iter().enumerate() {
                        let v = p.series[0].values[i].ok_or("missing_value")?;
                        card.panels.push(([MARGIN, y + 8, 16, 16], COLORS[i]));
                        y = card
                            .paragraph(
                                &format!("{}    {}", l, v),
                                MARGIN + 32,
                                y,
                                INNER - 32,
                                24,
                                INK,
                            )
                            .ok_or("missing_glyph")?
                            + 4;
                    }
                } else {
                    for (i, v) in p.entries().iter().enumerate() {
                        card.panels.push(([MARGIN, y + 8, 16, 16], COLORS[i]));
                        y = card
                            .paragraph(v, MARGIN + 32, y, INNER - 32, 23, INK)
                            .ok_or("missing_glyph")?
                            + 8;
                    }
                }
                let sheet = self.room(y + 32)?;
                let top = sheet.b.height;
                sheet
                    .b
                    .panels
                    .push(([20, top, PREVIEW - 40, y + 16], PAPER));
                for (mut rect, color) in card.panels {
                    rect[1] += top;
                    sheet.b.panels.push((rect, color))
                }
                for mut t in card.text {
                    t.y += top;
                    sheet.b.text.push(t)
                }
                sheet.plots.push((top + start, p));
                sheet.b.height += y + 32;
            }
        }
        Ok(())
    }
}
pub(in crate::im_gateway) fn render_tree(
    tree: &Tree,
    max: usize,
    limit: usize,
) -> Draw<Vec<Vec<u8>>> {
    let mut flow = Flow {
        pages: vec![],
        max,
        title: &tree.title,
    };
    for n in &tree.children {
        flow.add(n)?
    }
    let count = flow.pages.len();
    let mut remaining = 12 * 1024 * 1024usize;
    let mut images = vec![];
    for (i, mut sheet) in flow.pages.into_iter().enumerate() {
        let h = sheet.b.height + if count > 1 { 56 } else { 12 };
        if h > HEIGHT {
            return Err("component_too_tall");
        }
        let mut img = RgbImage::from_pixel(PREVIEW * SCALE, h * SCALE, Rgb(MIST));
        if count > 1 {
            sheet
                .b
                .paragraph(
                    &format!("{}  /  {}", i + 1, count),
                    MARGIN,
                    h - 45,
                    INNER,
                    22,
                    MUTED,
                )
                .ok_or("missing_glyph")?;
        }
        for &(y, p) in &sheet.plots {
            plot::measure(&mut sheet.b, p, y).ok_or("missing_glyph")?
        }
        sheet.b.draw_layers(&mut img, None);
        for (y, p) in sheet.tables {
            table_card(&mut img, &p, y, 1, 1).ok_or("missing_glyph")?
        }
        for (y, p) in sheet.plots {
            plot::paint(&mut img, p, y)
        }
        for (y, asset) in sheet.pictures {
            plot::landscape(&mut img, y, asset)
        }
        let png = encode(&img).ok_or("encode_error")?;
        if png.len() > limit {
            return Err("image_bytes");
        }
        remaining = remaining.checked_sub(png.len()).ok_or("total_bytes")?;
        images.push(png)
    }
    Ok(images)
}
