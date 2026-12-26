/// Rewrites top-level statement-starting `const`/`let` declarations to `var` so multi-turn
/// scripts in a persistent QuickJS REPL can redeclare names like `const tab = ...` across turns
/// (matching Node.js REPL / DevTools Console ergonomics) while preserving block-scoped
/// `const`/`let` inside `{ ... }`, functions, `for (let ...)`, strings, comments, and regexes.
pub(crate) fn rewrite_top_level_lexical_declarations(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut template_brace_depths: Vec<usize> = Vec::new();
    let mut in_template = false;
    let mut at_stmt_start = true;
    let mut prev_non_ws: Option<u8> = None;

    while i < len {
        let b = bytes[i];

        if in_template {
            if b == b'\\' && i + 1 < len {
                let start = i;
                i += 2;
                while i < len && !code.is_char_boundary(i) {
                    i += 1;
                }
                out.push_str(&code[start..i]);
                continue;
            }
            if b == b'`' {
                out.push('`');
                i += 1;
                in_template = false;
                prev_non_ws = Some(b'`');
                continue;
            }
            if b == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                out.push_str("${");
                i += 2;
                template_brace_depths.push(brace_depth);
                brace_depth += 1;
                in_template = false;
                at_stmt_start = false;
                prev_non_ws = Some(b'{');
                continue;
            }
            let ch = code[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        // Single-line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&code[start..i]);
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            out.push_str(&code[start..i]);
            continue;
        }
        // Quoted string literal
        if b == b'\'' || b == b'"' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    while i < len && !code.is_char_boundary(i) {
                        i += 1;
                    }
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                let ch = code[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            out.push_str(&code[start..i]);
            at_stmt_start = false;
            prev_non_ws = Some(quote);
            continue;
        }
        // Template literal start
        if b == b'`' {
            out.push('`');
            i += 1;
            in_template = true;
            at_stmt_start = false;
            prev_non_ws = Some(b'`');
            continue;
        }
        // Single-line regex literal after expression-leading punctuation
        if b == b'/'
            && matches!(
                prev_non_ws,
                None | Some(
                    b'=' | b'('
                        | b','
                        | b':'
                        | b'['
                        | b'!'
                        | b'&'
                        | b'|'
                        | b'?'
                        | b'{'
                        | b'}'
                        | b';'
                        | b'\n'
                )
            )
        {
            if let Some(end_idx) = scan_single_line_regex(code, i) {
                out.push_str(&code[i..end_idx]);
                i = end_idx;
                at_stmt_start = false;
                prev_non_ws = Some(b'/');
                continue;
            }
        }

        // Whitespace
        if b.is_ascii_whitespace() {
            out.push(b as char);
            i += 1;
            if b == b'\n'
                && brace_depth == 0
                && paren_depth == 0
                && bracket_depth == 0
                && prev_non_ws != Some(b'.')
            {
                at_stmt_start = true;
            }
            continue;
        }

        // Delimiters & nesting
        match b {
            b'{' => {
                brace_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('{');
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                out.push('}');
                i += 1;
                if template_brace_depths.last().copied() == Some(brace_depth) {
                    template_brace_depths.pop();
                    in_template = true;
                } else if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                }
                prev_non_ws = Some(b);
                continue;
            }
            b'(' => {
                paren_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('(');
                i += 1;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push(')');
                i += 1;
                continue;
            }
            b'[' => {
                bracket_depth += 1;
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push('[');
                i += 1;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                at_stmt_start = false;
                prev_non_ws = Some(b);
                out.push(']');
                i += 1;
                continue;
            }
            b';' => {
                if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                }
                prev_non_ws = Some(b);
                out.push(';');
                i += 1;
                continue;
            }
            _ => {}
        }

        // Identifiers / keywords
        if is_js_ident_start_byte(b) {
            let start = i;
            let ch = code[i..].chars().next().unwrap();
            i += ch.len_utf8();
            while i < len {
                let next_ch = code[i..].chars().next().unwrap();
                if next_ch.is_ascii() {
                    if !is_js_ident_byte(bytes[i]) {
                        break;
                    }
                    i += 1;
                } else if next_ch.is_alphanumeric() {
                    i += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            let ident = &code[start..i];
            let is_top_level = brace_depth == 0 && paren_depth == 0 && bracket_depth == 0;
            if is_top_level
                && at_stmt_start
                && prev_non_ws != Some(b'.')
                && (ident == "const" || ident == "let")
                && next_token_starts_binding(code, i)
            {
                out.push_str("var");
            } else {
                out.push_str(ident);
            }
            at_stmt_start = false;
            prev_non_ws = Some(b'a');
            continue;
        }

        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
        at_stmt_start = false;
        prev_non_ws = if ch.is_ascii() { Some(b) } else { Some(b'a') };
    }

    out
}

fn is_js_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn next_token_starts_binding(code: &str, mut idx: usize) -> bool {
    let bytes = code.as_bytes();
    let len = bytes.len();
    while idx < len {
        if bytes[idx].is_ascii_whitespace() {
            idx += 1;
        } else if bytes[idx] == b'/' && idx + 1 < len && bytes[idx + 1] == b'/' {
            idx += 2;
            while idx < len && bytes[idx] != b'\n' {
                idx += 1;
            }
        } else if bytes[idx] == b'/' && idx + 1 < len && bytes[idx + 1] == b'*' {
            idx += 2;
            while idx + 1 < len && !(bytes[idx] == b'*' && bytes[idx + 1] == b'/') {
                idx += 1;
            }
            idx = (idx + 2).min(len);
        } else {
            break;
        }
    }
    if idx >= len {
        return false;
    }
    let next = bytes[idx];
    next == b'{' || next == b'[' || is_js_ident_start_byte(next)
}

fn scan_single_line_regex(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut in_class = false;
    while i < len {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if b == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b']' {
            in_class = false;
            i += 1;
            continue;
        }
        if b == b'/' && !in_class {
            i += 1;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        let ch = code[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

pub(crate) fn code_contains_await(code: &str) -> bool {
    let bytes = code.as_bytes();
    let needle = b"await";
    if bytes.len() < needle.len() {
        return false;
    }
    for i in 0..=(bytes.len() - needle.len()) {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || !is_js_ident_byte(bytes[i - 1]);
            let next_ok =
                i + needle.len() == bytes.len() || !is_js_ident_byte(bytes[i + needle.len()]);
            if prev_ok && next_ok {
                return true;
            }
        }
    }
    false
}

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
