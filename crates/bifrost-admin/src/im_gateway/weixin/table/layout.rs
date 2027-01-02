//! Measure in logical pixels. A page is also the unit of durable text recovery.
use super::{raster::Letter, Alignment, Table};
use std::sync::Arc;

pub(super) const SCALE: u32 = 3;
pub(super) const EM: u32 = 28;
pub(super) const LINE: u32 = 38;
pub(super) const PAD: u32 = 10;
// Fit roughly 26 full-size characters across a phone. Preserve at least
// four per long column before starting another group with the same key.
pub(super) const PREVIEW: u32 = 26 * EM;
pub(super) const REPORT_INSET: u32 = 40;
const MAX_PIXELS: u32 = 16 * 1024 * 1024;
const MAX_GLYPHS: usize = 128 * 1024;

#[derive(Clone)]
pub(super) struct Column {
    pub index: usize,
    pub width: u32,
    pub align: Alignment,
}

pub(super) type Line = (Vec<Letter>, f32);

pub(super) struct Row {
    pub cells: Vec<Vec<Line>>,
    pub height: u32,
}

pub(super) struct Page {
    pub columns: Vec<Column>,
    pub header: Arc<Row>,
    pub rows: Vec<Row>,
    pub first: usize,
    pub width: u32,
    pub height: u32,
}

pub(super) fn wrap(letters: Vec<Letter>, width: u32) -> Vec<Line> {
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
            // A wide next glyph may not fit beside the carried word.
            if carry + letter.advance > width as f32 {
                line.extend(tail);
                lines.push((std::mem::take(&mut line), used));
                used = 0.;
            } else {
                lines.push((line, used - carry));
                line = tail;
                used = carry;
            }
        }
        used += letter.advance;
        line.push(letter);
    }
    lines.push((line, used));
    lines
}

impl Row {
    fn new(
        row: &[String],
        columns: &[Column],
        remaining: &mut usize,
        padding: u32,
    ) -> Option<Self> {
        let mut cells = Vec::new();
        let mut height = 0;
        for col in columns {
            let cell = &row[col.index];
            *remaining = remaining.checked_sub(cell.chars().count())?;
            let letters = cell.chars().map(Letter::new).collect::<Option<Vec<_>>>()?;
            let lines = wrap(letters, col.width - 2 * PAD);
            height = height.max(lines.len() as u32 * LINE + padding);
            cells.push(lines);
        }
        Some(Self { cells, height })
    }
}

fn groups(table: &Table, limit: usize, available: u32, minimum: u32) -> Option<Vec<Vec<Column>>> {
    let mut widths = vec![EM; table.align.len()];
    for row in &table.rows {
        for (cell, width) in row.iter().zip(&mut widths) {
            let mut measured = 0.;
            for ch in cell.chars() {
                let advance = Letter::new(ch)?.advance;
                if !(0.0..=4.0 * EM as f32).contains(&advance) {
                    return None;
                }
                measured += advance;
            }
            *width = (*width).max(measured.ceil() as u32);
        }
    }
    let mut groups = Vec::new();
    let mut next = 1;
    loop {
        if groups.len() >= limit {
            return None;
        }
        let mut columns = Vec::new();
        let mut free = available;
        for index in std::iter::once(0).chain(next..widths.len()) {
            let width = widths[index].min(minimum) + 2 * PAD;
            if width > free {
                break;
            }
            columns.push(Column {
                index,
                width,
                align: table.align[index],
            });
            free -= width;
            if index != 0 {
                next = index + 1;
            }
        }
        // Water-fill only columns that need wrapping. Every iteration either
        // satisfies a column or consumes all remaining whole pixels.
        loop {
            let hungry = |c: &Column| c.width < widths[c.index] + 2 * PAD;
            let count = columns.iter().filter(|c| hungry(c)).count() as u32;
            if count == 0 || free < count {
                break;
            }
            let share = free / count;
            for col in columns.iter_mut().filter(|c| hungry(c)) {
                let extra = share.min(widths[col.index] + 2 * PAD - col.width);
                col.width += extra;
                free -= extra;
            }
        }
        groups.push(columns);
        if next == widths.len() {
            return Some(groups);
        }
    }
}

// Measure only. Tree pagination must account for preceding blocks and repeat
// the header at the actual break, not an estimated fixed banner offset.
pub(super) fn tree_tables(table: &Table) -> Option<Vec<Page>> {
    let available = PREVIEW - 2 * REPORT_INSET;
    let mut remaining = MAX_GLYPHS;
    let mut result = Vec::new();
    // Reserve seven full-width characters for wide narrative cells. The
    // key column is retained in every horizontal group.
    for mut columns in groups(table, table.align.len(), available, 7 * EM)? {
        let extra = available - columns.iter().map(|c| c.width).sum::<u32>();
        let count = columns.len() as u32;
        for (i, col) in columns.iter_mut().enumerate() {
            col.width += extra / count + u32::from((i as u32) < extra % count);
        }
        let header = Arc::new(Row::new(&table.rows[0], &columns, &mut remaining, 26)?);
        let mut rows = Vec::new();
        for row in &table.rows[1..] {
            rows.push(Row::new(row, &columns, &mut remaining, 26)?);
        }
        result.push(Page {
            columns,
            height: header.height,
            header,
            rows,
            first: 1,
            width: available,
        });
    }
    Some(result)
}

pub(super) fn paginate(table: &Table, limit: usize) -> Option<Vec<Page>> {
    paginate_with_banner(table, limit, 0)
}

pub(super) fn paginate_with_banner(table: &Table, limit: usize, banner: u32) -> Option<Vec<Page>> {
    let mut pages = Vec::new();
    let mut remaining = MAX_GLYPHS;
    let (available, padding) = if banner > 0 {
        (PREVIEW - REPORT_INSET * 2, 26)
    } else {
        (PREVIEW, 16)
    };
    for mut columns in groups(table, limit, available, 4 * EM)? {
        if banner > 0 {
            let extra = available - columns.iter().map(|c| c.width).sum::<u32>();
            let count = columns.len() as u32;
            for (i, col) in columns.iter_mut().enumerate() {
                col.width += extra / count + u32::from((i as u32) < extra % count);
            }
        }
        let width: u32 = columns.iter().map(|c| c.width).sum();
        let canvas_width = if banner > 0 { PREVIEW } else { width };
        let max_height =
            (MAX_PIXELS / (SCALE * SCALE * canvas_width) - LINE).checked_sub(banner)?;
        let header = Arc::new(Row::new(&table.rows[0], &columns, &mut remaining, padding)?);
        let start = |first| Page {
            columns: columns.clone(),
            header: header.clone(),
            rows: Vec::new(),
            first,
            width,
            height: header.height,
        };
        let mut page = start(1);
        for (i, row) in table.rows.iter().enumerate().skip(1) {
            let row = Row::new(row, &columns, &mut remaining, padding)?;
            if !page.rows.is_empty() && page.height + row.height > max_height.min(width * 6) {
                pages.push(page);
                if pages.len() >= limit {
                    return None;
                }
                page = start(i);
            }
            page.height += row.height;
            if page.height > max_height {
                return None;
            }
            page.rows.push(row);
        }
        if page.height > max_height || pages.len() >= limit {
            return None;
        }
        pages.push(page);
    }
    Some(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weixin_table_long_export_preserves_rows_and_stays_within_pixel_budget() {
        let mut source = "Key|Mon|Tue|Wed|Thu|Fri\n---|---|---|---|---|---".to_owned();
        for i in 0..65 {
            source.push_str(&format!("\nR{i:02}|{}1|2|3|4|5", " ".repeat(520)));
        }
        assert!(source.len() > 32 * 1024);
        let table = Table::wide(&source).unwrap();
        let pages = paginate(&table, 3).unwrap();
        assert_eq!(pages.len(), 2);
        assert!(paginate(&table, 1).is_none());
        let mut restored = Vec::new();
        for page in pages {
            let projected = page.markdown(&source, 6);
            assert!(projected.starts_with("Key|Mon|Tue|Wed|Thu|Fri\n---|---|---|---|---|---\n"));
            restored.extend(projected.lines().skip(2).map(str::to_owned));
            assert!(page.width * (page.height + LINE) * SCALE * SCALE <= MAX_PIXELS);
        }
        assert_eq!(restored, source.lines().skip(2).collect::<Vec<_>>());
    }

    #[test]
    fn weixin_table_measurement_wraps_and_bounds_pathological_grids() {
        let wide = format!(
            "Key|{}\n---|{}\nabc|{}",
            "WWWW|".repeat(11),
            "---|".repeat(11),
            "data|".repeat(11)
        );
        let table = Table::wide(&wide).unwrap();
        assert_eq!(paginate(&table, 3).unwrap().len(), 3);
        assert!(paginate(&table, 2).is_none());
        let huge = format!(
            "{}\n{}\n{}",
            "x|".repeat(2048),
            "-|".repeat(2048),
            "y|".repeat(2048)
        );
        assert!(paginate(&Table::wide(&huge).unwrap(), 3).is_none());
        for length in [12_000, MAX_GLYPHS + 1] {
            let giant = format!("Item|Description\n---|---\nA|{}", "z".repeat(length));
            assert!(paginate(&Table::wide(&giant).unwrap(), 3).is_none());
        }
        let input = "i iiiW";
        let letters: Vec<_> = input.chars().map(|c| Letter::new(c).unwrap()).collect();
        let width = letters[..5].iter().map(|l| l.advance).sum::<f32>().ceil() as u32;
        let lines = wrap(letters, width);
        assert_eq!(
            lines.iter().map(|(l, _)| l.len()).sum::<usize>(),
            input.len()
        );
        assert!(lines.iter().all(|(_, w)| *w <= width as f32));
    }
}
