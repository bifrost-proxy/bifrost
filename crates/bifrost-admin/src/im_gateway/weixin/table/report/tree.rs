//! Flow layout for display nodes. Interaction nodes never paint simulated controls.
mod flow;
mod plot;
use super::super::layout::{tree_tables, Row};
use super::*;
use crate::im_gateway::view_preview::tree::{
    Asset, Kind, Layout, Node, Plot, Style, Tree, Variant,
};
use flow::Picture;
mod paginate;
use paginate::paginate;

type Draw<T> = Result<T, &'static str>;

const HEIGHT: u32 = 2460;
// Tree typography is measured at roughly twice the display size on a phone.
pub(super) const PRIMARY: Color = [28, 36, 49];
pub(super) const SECONDARY: Color = [79, 92, 111];
const TAG: Color = [38, 83, 158];
const SURFACE: Color = [245, 247, 250];
const COLORS: [Color; 12] = [
    [30, 120, 212],
    [20, 142, 127],
    [120, 100, 199],
    [218, 140, 55],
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
    pictures: Vec<Picture>,
    keep: bool,
    backgrounds: Vec<(usize, u32, u32)>,
    card: Option<usize>,
}
struct Measure<'a> {
    blocks: Vec<Sheet<'a>>,
    title: &'a str,
    card: Option<usize>,
}

fn typography(style: Style) -> (u32, Color) {
    match style {
        Style::Title | Style::Metric => (36, PRIMARY),
        Style::Heading | Style::Strong => (31, PRIMARY),
        Style::Muted | Style::Strike => (24, SECONDARY),
        Style::Error => (26, [170, 67, 64]),
        Style::Success => (26, [5, 117, 96]),
        Style::Info | Style::Tag => (26, TAG),
        Style::Warning => (26, [164, 93, 22]),
        Style::Code => (23, PRIMARY),
        _ => (26, PRIMARY),
    }
}
impl<'a> Measure<'a> {
    fn block(&mut self) -> Draw<&mut Sheet<'a>> {
        if self.blocks.len() >= 4096 {
            return Err("plan_limit");
        }
        self.blocks.push(Sheet {
            card: self.card,
            ..Sheet::default()
        });
        Ok(self.blocks.last_mut().unwrap())
    }
    fn text(&mut self, text: &str, style: Style) -> Draw<()> {
        let (size, color) = typography(style);
        let previous = self.card;
        if text.contains('\n') && previous.is_none() {
            self.card = Some(self.blocks.len())
        }
        let mut gap = 0;
        for line in text.lines() {
            if line.trim().is_empty() {
                gap = 14;
                continue;
            }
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
                let compact = self.card.is_some();
                let top = if compact { 8 } else { 12 };
                let height = top + gap + chunk.len() as u32 * (size + 12);
                let sheet = self.block()?;
                sheet.keep = matches!(style, Style::Heading | Style::Title | Style::Strike)
                    || (rich && line.starts_with("**"));
                let b = &mut sheet.b;
                if !compact {
                    b.panels.push(([20, 0, PREVIEW - 40, height + 6], PAPER));
                }
                for (i, line) in chunk.iter().enumerate() {
                    let y = top + gap + size + (size + 12) * i as u32;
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
                b.height = height + if compact { 0 } else { 18 };
                gap = 0;
            }
        }
        if self.card != previous {
            self.blocks.last_mut().ok_or("missing_glyph")?.b.height += 18;
        }
        self.card = previous;
        Ok(())
    }
    // Compact text siblings share a row only when both fit naturally.
    // The fallback keeps full-size text and source order.
    fn pair(&mut self, left: &Node, right: &Node) -> Draw<bool> {
        let mut b = Banner::default();
        let (Node::Text { style: a, .. }, Node::Text { style: b_style, .. }) = (left, right) else {
            return Ok(false);
        };
        let size = typography(*a).0.max(typography(*b_style).0);
        let height = size + 24;
        for (i, n) in [left, right].into_iter().enumerate() {
            let Node::Text { text, style } = n else {
                return Ok(false);
            };
            if !matches!(
                style,
                Style::Body
                    | Style::Tag
                    | Style::Muted
                    | Style::Metric
                    | Style::Strong
                    | Style::Success
                    | Style::Info
                    | Style::Warning
                    | Style::Error
            ) || text.contains(['\n', '\r'])
            {
                return Ok(false);
            }
            let (_, color) = typography(*style);
            let y = b
                .paragraph(text, MARGIN + i as u32 * 350, 9, INNER - 350, size, color)
                .ok_or("missing_glyph")?;
            if y > 9 + size + 12 {
                return Ok(false);
            }
        }
        for x in [36, 386] {
            b.panels.push(([x, 0, 306, height], SURFACE))
        }
        b.height = height + 9;
        self.block()?.b = b;
        Ok(true)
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
                let previous = self.card;
                if matches!(layout, Layout::Card | Layout::Dialog)
                    || (previous.is_none()
                        && matches!(layout, Layout::List | Layout::Steps | Layout::Stack)
                        && children.iter().all(|n| matches!(n, Node::Text { .. })))
                {
                    self.card = Some(self.blocks.len());
                }
                if !title.is_empty() {
                    let start = self.blocks.len();
                    self.text(title, Style::Heading)?;
                    if *layout == Layout::Section {
                        for heading in &mut self.blocks[start..] {
                            heading.b.panels.clear();
                        }
                    }
                }
                let mut i = 0;
                while i < children.len() {
                    if matches!(layout, Layout::Tabs | Layout::Carousel | Layout::Accordion)
                        && i != *active
                    {
                        i += 1;
                        continue;
                    }
                    let node = &children[i];
                    if matches!(
                        layout,
                        Layout::Row | Layout::Gallery | Layout::Stack | Layout::Section
                    ) {
                        let n = if matches!(
                            node,
                            Node::Text {
                                style: Style::Tag,
                                ..
                            }
                        ) {
                            self.tags(&children[i..])?
                        } else {
                            self.grid(&children[i..])?
                        };
                        if n > 0 {
                            i += n;
                            continue;
                        }
                    }
                    if *layout == Layout::Row
                        && i + 1 < children.len()
                        && self.pair(node, &children[i + 1])?
                    {
                        i += 2;
                        continue;
                    }
                    if matches!(layout, Layout::List | Layout::Steps) && children.len() > 1 {
                        if let Node::Text { text, style } = node {
                            let prefix = format!("{}. ", i + 1);
                            if !text.starts_with(&prefix) {
                                self.text(&format!("{prefix}{text}"), *style)?;
                                i += 1;
                                continue;
                            }
                        }
                    }
                    self.add(node)?;
                    i += 1;
                }
                if let Some(last) = self
                    .blocks
                    .last_mut()
                    .filter(|l| self.card != previous && l.card == self.card)
                {
                    last.b.height += 18;
                }
                self.card = previous;
            }
            Node::Text { text, style } => self.text(text, *style)?,
            Node::Rule {} => {
                let b = &mut self.block()?.b;
                b.panels
                    .push(([MARGIN, b.height + 5, INNER, 1], [210, 223, 240]));
                b.height += 24;
            }
            Node::Metrics { items } => {
                let in_card = self.card.is_some();
                let b = &mut self.block()?.b;
                let top = b.height;
                let inset = if in_card { MARGIN } else { 20 };
                let width = (PREVIEW - 2 * inset + 14) / items.len() as u32;
                let mut end = top;
                for (i, m) in items.iter().enumerate() {
                    let x = inset + 18 + i as u32 * width;
                    let y = b
                        .paragraph(&m.label, x, top + 17, width - 50, 25, SECONDARY)
                        .ok_or("missing_glyph")?;
                    end = end.max(
                        b.paragraph(
                            &m.value,
                            x,
                            y + 8,
                            width - 50,
                            36,
                            match m.value.chars().next() {
                                Some('+') => [5, 117, 96],
                                Some('-' | '−') => [165, 66, 52],
                                _ => PRIMARY,
                            },
                        )
                        .ok_or("missing_glyph")?
                            + 12,
                    );
                }
                for i in 0..items.len() as u32 {
                    b.panels.push((
                        [inset + i * width, top, width - 14, end - top],
                        if in_card { SURFACE } else { PAPER },
                    ))
                }
                b.height = end + 16;
            }
            Node::Picture { asset, alt } => {
                let sheet = self.block()?;
                let top = sheet.b.height;
                sheet.pictures.push(Picture {
                    x: 84,
                    y: top,
                    width: 560,
                    asset: *asset,
                });
                sheet.b.height = sheet
                    .b
                    .paragraph(alt, MARGIN, top + 350, INNER, 22, SECONDARY)
                    .ok_or("missing_glyph")?
                    + 16;
            }
            Node::Table(grid) => {
                let mut rows = vec![grid.columns.clone()];
                rows.extend(grid.rows.clone());
                let align = (0..grid.columns.len())
                    .map(|i| {
                        if i == 0
                            || grid.rows.iter().any(|r| {
                                r[i].chars().count() > 12
                                    || r[i].chars().next().is_some_and(char::is_alphabetic)
                            })
                        {
                            Alignment::Left
                        } else {
                            Alignment::Right
                        }
                    })
                    .collect::<Vec<_>>();
                if grid.rows.is_empty() {
                    let mut row = vec![String::new(); align.len()];
                    row[0] = "暂无记录".into();
                    rows.push(row)
                }
                for page in tree_tables(&Table { rows, align }).ok_or("table_limit")? {
                    self.block()?.tables.push((0, page))
                }
            }
            Node::Plot(p) => {
                let mut card = Banner::default();
                let y = if p.title == self.title {
                    16
                } else {
                    card.paragraph(&p.title, MARGIN, 20, INNER, 31, PRIMARY)
                        .ok_or("missing_glyph")?
                };
                let start = y + 28;
                let mut y = start + plot::height(p);
                if !p.x_label.is_empty() || !p.y_label.is_empty() {
                    y = card
                        .paragraph(
                            &format!("{}    {}", p.x_label, p.y_label),
                            MARGIN,
                            y,
                            INNER,
                            22,
                            SECONDARY,
                        )
                        .ok_or("missing_glyph")?
                        + 6
                }
                y = plot::legend(&mut card, p, y).ok_or("missing_glyph")?;
                let sheet = self.block()?;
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
#[derive(Debug)]
pub(in crate::im_gateway) struct Batch {
    pub images: Vec<Vec<u8>>,
    pub total: usize,
    pub next: Option<usize>,
    pub limit: Option<&'static str>,
}

pub(in crate::im_gateway) fn render_tree(
    tree: &Tree,
    first: usize,
    max: usize,
    limit: usize,
) -> Draw<Batch> {
    let mut plan = Measure {
        blocks: vec![],
        title: &tree.title,
        card: None,
    };
    let mut nodes = tree.children.as_slice();
    while !nodes.is_empty() {
        // Root-level text siblings also form a reading group. Never cross
        // a rule, question, picture, or other intervening node.
        let run = nodes
            .iter()
            .take_while(|n| matches!(n, Node::Text { .. }))
            .count();
        if run > 1 {
            plan.card = Some(plan.blocks.len());
            for node in &nodes[..run] {
                plan.add(node)?;
            }
            if let Some(last) = plan.blocks.last_mut() {
                last.b.height += 18;
            }
            plan.card = None;
            nodes = &nodes[run..];
            continue;
        }
        let n = if matches!(
            nodes[0],
            Node::Group {
                layout: Layout::Card,
                ..
            }
        ) {
            plan.grid(nodes)?
        } else {
            0
        };
        if n == 0 {
            plan.add(&nodes[0])?;
        }
        nodes = &nodes[n.max(1)..];
    }
    let sheets = paginate(plan.blocks, &tree.title)?;
    let count = sheets.len();
    if first == 0 || first > count {
        return Err("invalid_page");
    }
    if max == 0 {
        return Err("disabled");
    }
    let mut remaining = 12 * 1024 * 1024usize;
    let mut images = vec![];
    let mut reason = None;
    for (i, mut sheet) in sheets
        .into_iter()
        .enumerate()
        .skip(first - 1)
        .take(max.min(3))
    {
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
                    SECONDARY,
                )
                .ok_or("missing_glyph")?;
        }
        for &(y, p) in &sheet.plots {
            plot::measure(&mut sheet.b, p, y).ok_or("missing_glyph")?
        }
        for (_, top, bot) in sheet.backgrounds {
            rounded(&mut img, [20, top, PREVIEW - 40, bot - top], 24, PAPER);
        }
        sheet.b.draw_layers(&mut img, None);
        for (y, p) in sheet.tables {
            table_card(&mut img, &p, y, 1, 1, true).ok_or("missing_glyph")?
        }
        for (y, p) in sheet.plots {
            plot::paint(&mut img, p, y)
        }
        for pic in sheet.pictures {
            plot::landscape(&mut img, pic)
        }
        let png = encode(&img).ok_or("encode_error")?;
        if png.len() > limit {
            return Err("image_bytes");
        }
        if png.len() > remaining {
            reason = Some("total_bytes");
            break;
        }
        remaining -= png.len();
        images.push(png)
    }
    let next = (first + images.len() <= count).then_some(first + images.len());
    if next.is_some() && reason.is_none() {
        reason = Some("page_limit")
    }
    Ok(Batch {
        images,
        total: count,
        next,
        limit: reason,
    })
}
