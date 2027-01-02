//! Horizontal runs are atomic page fragments. When a column cannot hold the
//! measured text, the normal single-column renderer retains the full contents.
use super::*;

pub(super) struct Picture {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub asset: Asset,
}

fn one_line(text: &str, size: u32, width: u32) -> Draw<bool> {
    if text.contains(['\n', '\r']) {
        return Ok(false);
    }
    Ok(plot::width(text, size).ok_or("missing_glyph")? <= width as f32)
}

impl<'a> Measure<'a> {
    // Flow chips with their natural width, leaving an oversized tag to text().
    pub(super) fn tags(&mut self, children: &[Node]) -> Draw<usize> {
        let mut used = 0;
        let mut x = MARGIN;
        let mut row = Banner::default();
        for child in children {
            let Node::Text {
                style: Style::Tag,
                text,
            } = child
            else {
                break;
            };
            if !one_line(text, 26, INNER - 32)? {
                break;
            }
            let width = plot::width(text, 26).ok_or("missing_glyph")?.ceil() as u32 + 32;
            if x + width > PREVIEW - MARGIN {
                break;
            }
            row.panels.push(([x, 0, width, 50], [231, 240, 254]));
            row.paragraph(text, x + 16, 7, width - 32, 26, TAG)
                .ok_or("missing_glyph")?;
            x += width + 12;
            used += 1;
        }
        if used > 0 {
            row.height = 60;
            self.block()?.b = row;
        }
        Ok(used)
    }

    // A row of thumbnails uses direct native vector geometry at the cell
    // width. Captions and text keep their ordinary font sizes.
    fn tile(block: &mut Sheet<'a>, node: &Node, x: u32, width: u32) -> Draw<bool> {
        let mut y = 14;
        let content = match node {
            Node::Picture { .. } => std::slice::from_ref(node),
            Node::Group {
                layout: Layout::Card,
                title,
                children,
                ..
            } if title.is_empty() => children.as_slice(),
            _ => return Ok(false),
        };
        for (i, n) in content.iter().enumerate() {
            let (text, size, color, strike) = match n {
                Node::Picture { asset, alt } if i == 0 => {
                    block.pictures.push(Picture {
                        x,
                        y,
                        width,
                        asset: *asset,
                    });
                    y += width * 215 / 360 + 8;
                    (alt, 22, SECONDARY, false)
                }
                Node::Text { style, text } if *style != Style::Markdown => {
                    let (size, color) = typography(*style);
                    (text, size, color, *style == Style::Strike)
                }
                _ => return Ok(false),
            };
            if !one_line(text, size, width)? {
                return Ok(false);
            }
            if strike {
                let w = plot::width(text, size).ok_or("missing_glyph")?.ceil() as u32;
                block.b.panels.push(([x, y + size - size / 3, w, 2], color));
            }
            y = block
                .b
                .paragraph(text, x, y, width, size, color)
                .ok_or("missing_glyph")?
                + 3;
            if y > 640 {
                return Ok(false);
            }
        }
        block
            .b
            .panels
            .insert(0, ([x - 16, 0, width + 32, y + 6], PAPER));
        block.b.height = block.b.height.max(y + 16);
        Ok(true)
    }

    pub(super) fn grid(&mut self, nodes: &'a [Node]) -> Draw<usize> {
        let same = nodes
            .iter()
            .take(3)
            .take_while(|n| {
                matches!(
                    (&nodes[0], n),
                    (Node::Picture { .. }, Node::Picture { .. })
                        | (
                            Node::Group {
                                layout: Layout::Card,
                                ..
                            },
                            Node::Group {
                                layout: Layout::Card,
                                ..
                            }
                        )
                )
            })
            .count();
        let max = if same == 3 && matches!(nodes[0], Node::Picture { .. }) && nodes.len() != 4 {
            3
        } else {
            same.min(2)
        };
        for count in (2..=max).rev() {
            let mut block = Sheet::default();
            let pitch = (PREVIEW - 28) / count as u32;
            let mut fits = true;
            for (i, n) in nodes[..count].iter().enumerate() {
                if !Self::tile(&mut block, n, 36 + i as u32 * pitch, pitch - 44)? {
                    fits = false;
                    break;
                }
            }
            if fits {
                *self.block()? = block;
                return Ok(count);
            }
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn layout() -> Measure<'static> {
        Measure {
            blocks: vec![],
            card: None,
            title: "Test",
        }
    }
    #[test]
    fn view_preview_compact_runs_skip_blank_panels_and_flow_measured_tags() {
        let mut m = layout();
        m.text("**Note**\n\n- One\n- Two", Style::Markdown).unwrap();
        assert_eq!(m.blocks.len(), 3);
        assert_eq!(m.blocks[0].card, m.blocks[2].card);
        assert!(m.blocks[0].keep);
        assert!(m.blocks[1].b.text[0].y > m.blocks[2].b.text[0].y);
        let tags = ["a", "b", "c", "d"].map(|s| Node::Text {
            style: Style::Tag,
            text: s.into(),
        });
        let mut m = Measure {
            blocks: vec![],
            card: None,
            title: "",
        };
        assert_eq!(m.tags(&tags).unwrap(), 4);
        let row = &m.blocks[0].b;
        assert!(row
            .text
            .windows(2)
            .all(|t| t[0].y == t[1].y && t[0].x + (t[0].line.1.ceil() as u32) < t[1].x));
        let wide = [Node::Text {
            style: Style::Tag,
            text: "W".repeat(80),
        }];
        assert_eq!(m.tags(&wide).unwrap(), 0);
        let strong = Node::Text {
            style: Style::Strong,
            text: "Time".into(),
        };
        let body = Node::Text {
            style: Style::Body,
            text: "Place".into(),
        };
        assert!(m.pair(&strong, &body).unwrap());
        let t = &m.blocks[1].b.text;
        assert_eq!((t[0].size, t[0].y), (t[1].size, t[1].y));
    }
    #[test]
    fn view_preview_compact_tiles_preserve_order_caption_and_strike() {
        let picture = json!({"type":"Picture","asset":"lake","alt":"Park"});
        let card = json!({"type":"Group","layout":"card","children":[picture,{"type":"Text","style":"strike","text":"Was"}]});
        let nodes: Vec<Node> =
            serde_json::from_value(json!([picture, picture, picture, card, card])).unwrap();
        let mut m = Measure {
            blocks: vec![],
            card: None,
            title: "",
        };
        assert_eq!(m.grid(&nodes[..3]).unwrap(), 3);
        assert_eq!(m.grid(&nodes[3..]).unwrap(), 2);
        assert_eq!(m.blocks[0].b.text.len(), 3);
        assert_eq!(m.blocks[1].b.text.len(), 4);
        assert_eq!(
            m.blocks[1]
                .b
                .panels
                .iter()
                .filter(|(r, _)| r[3] == 2)
                .count(),
            2
        );
        for s in &m.blocks {
            assert!(s.pictures.windows(2).all(|p| p[0].x + p[0].width < p[1].x));
            assert!(s.pictures.iter().all(|p| p.x + p.width < PREVIEW));
        }
        let long = Node::Picture {
            asset: Asset::Lake,
            alt: "Wide ".repeat(10),
        };
        let pair = [
            long,
            Node::Picture {
                asset: Asset::Dawn,
                alt: "Sky".into(),
            },
        ];
        let mut m = Measure {
            blocks: vec![],
            card: None,
            title: "",
        };
        assert_eq!(m.grid(&pair).unwrap(), 0);
        assert!(m.blocks.is_empty());
    }
}
