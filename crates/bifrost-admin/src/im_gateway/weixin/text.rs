use super::WeixinProvider;

impl WeixinProvider {
    /// Weixin normally needs a blank line for a visible paragraph break, but
    /// inserting one between Markdown table rows terminates the table.
    pub(super) fn render_text_for_weixin(text: &str) -> String {
        Self::render_with_tables(text).0
    }

    pub(super) fn render_with_tables(text: &str) -> (String, Vec<std::ops::Range<usize>>) {
        let mut tables: Vec<std::ops::Range<usize>> = Vec::new();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines = normalized.split('\n').peekable();
        let mut rendered = String::with_capacity(normalized.len());
        let mut fence = None;
        let mut in_table = false;
        let mut breaks = 0;
        while let Some(line) = lines.next() {
            if !line.is_empty() {
                let columns = if is_code(line, &mut fence) {
                    None
                } else {
                    row_width(line)
                };
                let continuation = in_table && breaks == 1 && columns.is_some();
                in_table = continuation
                    || columns.is_some_and(|width| {
                        lines
                            .peek()
                            .is_some_and(|next| delimiter_width(next) == Some(width))
                    });
                if breaks > 0 {
                    let count = if continuation { 1 } else { breaks.max(2) };
                    rendered.extend(std::iter::repeat_n('\n', count));
                }
                let start = rendered.len();
                rendered.push_str(line);
                if continuation {
                    tables.last_mut().unwrap().end = rendered.len();
                } else if in_table {
                    tables.push(start..rendered.len());
                }
                breaks = 0;
            }
            if lines.peek().is_some() {
                breaks += 1;
            }
        }
        if breaks > 0 {
            rendered.extend(std::iter::repeat_n('\n', breaks.max(2)));
        }
        (rendered, tables)
    }
}

// Count only unescaped pipes, including optional outer borders. Two adjacent
// pipes delimit an empty cell; an even number of backslashes leaves a real pipe.
fn row_width(line: &str) -> Option<usize> {
    let line = line.trim();
    let mut pipes = 0;
    let mut escaped = false;
    let mut trailing = false;
    for byte in line.bytes() {
        trailing = byte == b'|' && !escaped;
        pipes += usize::from(trailing);
        escaped = byte == b'\\' && !escaped;
    }
    if pipes == 0 {
        return None;
    }
    let width = pipes + 1 - usize::from(line.starts_with('|')) - usize::from(trailing);
    (width > 0).then_some(width)
}

fn delimiter_width(line: &str) -> Option<usize> {
    if line.starts_with("    ") || line.starts_with('\t') || !line.contains('|') {
        return None;
    }
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    let mut width = 0;
    for cell in line.split('|') {
        let cell = cell.trim();
        let cell = cell.strip_prefix(':').unwrap_or(cell);
        let cell = cell.strip_suffix(':').unwrap_or(cell);
        if cell.is_empty() || !cell.bytes().all(|b| b == b'-') {
            return None;
        }
        width += 1;
    }
    Some(width)
}

fn is_code(line: &str, fence: &mut Option<(char, usize)>) -> bool {
    if line.starts_with("    ") || line.starts_with('\t') {
        return true;
    }
    let trimmed = line.trim_start();
    if let Some((marker, length)) = *fence {
        let rest = trimmed.trim_start_matches(marker);
        if trimmed.len() - rest.len() >= length && rest.trim().is_empty() {
            *fence = None;
        }
        return true;
    }
    if let Some(marker @ ('`' | '~')) = trimmed.chars().next() {
        let rest = trimmed.trim_start_matches(marker);
        let length = trimmed.len() - rest.len();
        if length >= 3 && (marker != '`' || !rest.contains('`')) {
            *fence = Some((marker, length));
            return true;
        }
    }
    false
}
