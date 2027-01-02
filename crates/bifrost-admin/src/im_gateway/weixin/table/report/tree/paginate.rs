//! Pack measured fragments before allocating a raster. Only the selected batch
//! is painted. No API request can retain a cursor or the tree on the server.
use super::*;
use std::collections::VecDeque;

const BOTTOM: u32 = HEIGHT - 64;
use crate::im_gateway::view_preview::MAX_TREE_PAGES;

fn page(title: &str) -> Draw<Sheet<'_>> {
    let mut sheet = Sheet::default();
    sheet.b.height = sheet
        .b
        .paragraph(title, MARGIN, 30, INNER, 40, PRIMARY)
        .ok_or("missing_glyph")?
        + 20;
    Ok(sheet)
}

impl<'a> Sheet<'a> {
    fn append(&mut self, block: Sheet<'a>) {
        let y = self.b.height;
        if let Some(id) = block.card {
            let end = y + block.b.height.saturating_sub(10);
            if let Some(last) = self
                .backgrounds
                .last_mut()
                .filter(|last| last.0 == id && last.2 + 10 == y)
            {
                last.2 = end;
            } else {
                self.backgrounds.push((id, y, end))
            }
        }
        for (mut rect, c) in block.b.panels {
            rect[1] += y;
            self.b.panels.push((rect, c))
        }
        for mut t in block.b.text {
            t.y += y;
            self.b.text.push(t)
        }
        self.tables
            .extend(block.tables.into_iter().map(|(t, p)| (t + y, p)));
        self.plots
            .extend(block.plots.into_iter().map(|(t, p)| (t + y, p)));
        self.pictures
            .extend(block.pictures.into_iter().map(|mut pic| {
                pic.y += y;
                pic
            }));
        self.b.height += block.b.height;
    }
    fn minimum(&self) -> u32 {
        self.tables.first().map_or(self.b.height, |(_, p)| {
            p.header.height + 32 + p.rows.first().map_or(0, |r| r.height)
        })
    }
}

// Very tall single cells may span sheets. Split at measured line boundaries,
// retaining every line once and preserving the column grid.
fn split_rows(rows: Vec<Row>, capacity: u32) -> Draw<VecDeque<Row>> {
    let per = capacity.saturating_sub(26) / LINE;
    if per == 0 {
        return Err("component_too_tall");
    }
    let mut parts = VecDeque::new();
    for row in rows {
        if row.height <= capacity {
            parts.push_back(row);
            continue;
        }
        let mut cells: Vec<_> = row.cells.into_iter().map(Vec::into_iter).collect();
        while let Some(lines) = cells.iter().map(|c| c.len()).max().filter(|n| *n > 0) {
            let take = lines.min(per as usize);
            parts.push_back(Row {
                height: take as u32 * LINE + 26,
                cells: cells
                    .iter_mut()
                    .map(|c| c.by_ref().take(take).collect())
                    .collect(),
            });
        }
    }
    Ok(parts)
}

pub(super) fn paginate<'a>(blocks: Vec<Sheet<'a>>, title: &'a str) -> Draw<Vec<Sheet<'a>>> {
    let mut pages = vec![page(title)?];
    let space = BOTTOM - pages[0].b.height;
    let mut queue = VecDeque::from(blocks);
    while let Some(mut block) = queue.pop_front() {
        let mut need = block.minimum().min(space);
        // If only the final photo would be pushed onto its own page,
        // carry its sibling with it. Never move content across a table.
        let final_pair =
            queue.len() == 1 && !block.pictures.is_empty() && !queue[0].pictures.is_empty();
        if block.keep || final_pair {
            for next in &queue {
                if need + next.minimum() > space {
                    break;
                }
                need += next.minimum();
                if !next.keep {
                    break;
                }
            }
        }
        let mut table = if let Some((_, mut grid)) = block.tables.pop() {
            let spare = space
                .checked_sub(grid.header.height + 32)
                .ok_or("component_too_tall")?;
            let rows = split_rows(std::mem::take(&mut grid.rows), spare)?;
            Some((grid, rows))
        } else {
            None
        };
        loop {
            if pages.last().unwrap().b.height + need > BOTTOM {
                if pages.len() >= MAX_TREE_PAGES {
                    return Err("plan_limit");
                }
                pages.push(page(title)?)
            }
            let current = pages.last_mut().unwrap();
            let Some((grid, rows)) = &mut table else {
                if current.b.height + block.b.height > BOTTOM {
                    return Err("component_too_tall");
                }
                current.append(block);
                break;
            };
            let mut part = Page {
                columns: grid.columns.clone(),
                header: grid.header.clone(),
                height: grid.header.height,
                width: grid.width,
                rows: vec![],
                first: grid.first,
            };
            while let Some(row) = rows.front() {
                if current.b.height + part.height + row.height + 32 > BOTTOM {
                    break;
                }
                let row = rows.pop_front().unwrap();
                part.height += row.height;
                part.rows.push(row);
                grid.first += 1;
            }
            if part.rows.is_empty() {
                return Err("component_too_tall");
            }
            let mut fragment = Sheet {
                card: block.card,
                ..Default::default()
            };
            fragment
                .b
                .panels
                .push(([20, 0, PREVIEW - 40, part.height + 16], PAPER));
            fragment.b.height = part.height + 32;
            fragment.tables.push((8, part));
            current.append(fragment);
            let Some(row) = rows.front() else { break };
            need = grid.header.height + row.height + 32;
        }
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn block(height: u32, keep: bool) -> Sheet<'static> {
        let mut s = Sheet::default();
        s.b.height = height;
        s.keep = keep;
        s
    }
    #[test]
    fn view_preview_heading_moves_with_next_and_planning_is_bounded() {
        let top = page("Read").unwrap().b.height;
        let available = BOTTOM - top;
        let pages = paginate(
            vec![
                block(available - 90, false),
                block(80, true),
                block(290, false),
            ],
            "Read",
        )
        .unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1].b.height, top + 370);
        assert_eq!(
            paginate(vec![block(available + 1, false)], "Read").err(),
            Some("component_too_tall")
        );
        let blocks = (0..=MAX_TREE_PAGES)
            .map(|_| block(available, false))
            .collect();
        assert_eq!(paginate(blocks, "Read").err(), Some("plan_limit"));
    }
    #[test]
    fn view_preview_tall_cells_keep_line_boundaries() {
        let rows = vec![Row {
            cells: vec![
                vec![(vec![], 1.)],
                (1..=5).map(|i| (vec![], i as f32)).collect(),
            ],
            height: 5 * LINE + 26,
        }];
        let split = split_rows(rows, 2 * LINE + 26).unwrap();
        assert_eq!(split.len(), 3);
        assert_eq!(
            split
                .iter()
                .flat_map(|r| r.cells[1].iter().map(|c| c.1))
                .collect::<Vec<_>>(),
            [1., 2., 3., 4., 5.]
        );
        assert!(split[1].cells[0].is_empty());
        assert_eq!(split_rows(vec![], 26).err(), Some("component_too_tall"));
    }
}
