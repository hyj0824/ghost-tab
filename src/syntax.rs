use std::collections::HashSet;

use crate::context::bm25::strip_declaration_modifiers;
use crate::context::collect_identifiers;

fn is_indent_scoped(lang_id: &str) -> bool {
    matches!(lang_id.to_ascii_lowercase().as_str(), "python" | "py")
}

fn line_indent(line: &str) -> usize {
    let mut n = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => n += 1,
            b'\t' => n += 4,
            _ => break,
        }
    }
    n
}

fn is_comment_only(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with("--")
}

fn is_scope_header_line(trimmed: &str) -> bool {
    if is_comment_only(trimmed) {
        return false;
    }
    let s = strip_declaration_modifiers(trimmed);
    const HEADERS: &[&str] = &[
        "fn ",
        "impl ",
        "impl<",
        "trait ",
        "struct ",
        "enum ",
        "class ",
        "def ",
        "function ",
        "interface ",
        "func ",
        "namespace ",
        "module ",
    ];
    if HEADERS.iter().any(|kw| s.starts_with(kw)) {
        return true;
    }
    // JS/TS/Java/C# method header ending in `{` with `(` (e.g. `render(page: Page) {`)
    let ends_block = trimmed.ends_with('{') || trimmed.ends_with(':');
    ends_block && trimmed.contains('(') && !is_control_flow_header(s)
}

fn is_control_flow_header(s: &str) -> bool {
    const CTRL: &[&str] = &[
        "if ", "if(", "elif ", "else", "for ", "for(", "while ", "while(", "match ", "switch ",
        "switch(", "catch ", "catch(", "try", "with ", "loop",
    ];
    CTRL.iter().any(|kw| s.starts_with(kw))
}

/// Lightweight universal RootPath Context Provider:
/// Walks upward from `cursor_line_1based` by indentation levels and extracts identifiers from
/// enclosing function / method / impl / class / interface headers across all languages.
pub fn extract_root_path_identifiers(text: &str, cursor_line_1based: usize) -> HashSet<String> {
    let mut out = HashSet::new();
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return out;
    }
    let row = cursor_line_1based
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));

    // Anchor initial indent on the cursor line or the nearest non-empty line above it.
    let mut min_indent = usize::MAX;
    for idx in (0..=row).rev() {
        let trimmed = lines[idx].trim();
        if !trimmed.is_empty() {
            min_indent = line_indent(lines[idx]);
            if is_scope_header_line(trimmed) {
                collect_header_span(&lines, idx, &mut out);
            }
            break;
        }
    }
    if min_indent == usize::MAX {
        return out;
    }

    let scan_floor = row.saturating_sub(250);
    for idx in (scan_floor..row).rev() {
        let line = lines[idx];
        let trimmed = line.trim();
        if is_comment_only(trimmed) {
            continue;
        }
        let ind = line_indent(line);
        if ind < min_indent {
            min_indent = ind;
            if is_scope_header_line(trimmed) {
                collect_header_span(&lines, idx, &mut out);
            }
            if min_indent == 0 && !is_control_flow_header(strip_declaration_modifiers(trimmed)) {
                break;
            }
        }
    }
    out
}

fn collect_header_span(lines: &[&str], start: usize, out: &mut HashSet<String>) {
    let end = (start + 4).min(lines.len());
    for &line in &lines[start..end] {
        collect_identifiers(line, out);
        let t = line.trim_end();
        if t.contains('{') || t.ends_with(':') {
            break;
        }
    }
}

/// Extracts a complete definition starting at `target_line_1based` (1-based) using universal
/// indentation (Python) or brace-depth (Rust/TS/JS/Go/C++/Java/...) rules.
/// Large classes/impls/traits exceeding `max_lines` are compressed into a concise signature
/// skeleton (header + field/method headers).
pub fn extract_definition_at_line(
    lang_id: &str,
    text: &str,
    target_line_1based: usize,
    max_lines: usize,
) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let row = target_line_1based.checked_sub(1)?;
    if row >= lines.len() || max_lines == 0 {
        return None;
    }
    if is_indent_scoped(lang_id) {
        Some(extract_indent_definition(&lines, row, max_lines))
    } else {
        Some(extract_brace_definition(&lines, row, max_lines))
    }
}

fn extract_indent_definition(lines: &[&str], start: usize, max_lines: usize) -> String {
    let base_indent = line_indent(lines[start]);

    // Find the end of the header (may span multiple lines if params wrap before `):`).
    let mut header_end = start;
    let mut paren_depth = 0i32;
    for (idx, &line) in lines
        .iter()
        .enumerate()
        .skip(start)
        .take(6.min(lines.len() - start))
    {
        for ch in line.chars() {
            match ch {
                '(' | '[' => paren_depth += 1,
                ')' | ']' => paren_depth -= 1,
                _ => {}
            }
        }
        header_end = idx;
        if paren_depth <= 0 && line.trim_end().ends_with(':') {
            break;
        }
    }

    // Find full block extent bounded at a reasonable scan cap.
    let scan_limit = (start + 200).min(lines.len());
    let mut last_non_empty = header_end + 1;
    for (idx, &line) in lines
        .iter()
        .enumerate()
        .take(scan_limit)
        .skip(header_end + 1)
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if line_indent(line) <= base_indent {
            break;
        }
        last_non_empty = idx + 1;
    }
    let block_end = last_non_empty;

    if block_end - start <= max_lines {
        return lines[start..block_end].join("\n");
    }

    // Large class/block: build a skeleton of header + direct child member signatures.
    let mut out: Vec<&str> = Vec::with_capacity(max_lines);
    for &line in &lines[start..=header_end] {
        if out.len() >= max_lines {
            break;
        }
        out.push(line);
    }

    let mut member_indent: Option<usize> = None;
    let mut idx = header_end + 1;
    while idx < block_end && out.len() < max_lines {
        let line = lines[idx];
        let trimmed = line.trim();
        if is_comment_only(trimmed) || trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
            idx += 1;
            continue;
        }
        let ind = line_indent(line);
        let target_ind = *member_indent.get_or_insert(ind);
        if ind == target_ind {
            let is_member = trimmed.starts_with("def ")
                || trimmed.starts_with("async def ")
                || trimmed.starts_with("class ")
                || trimmed.starts_with('@')
                || (trimmed.contains(':') && !trimmed.starts_with("return "));
            if is_member {
                out.push(line);
                if (trimmed.starts_with("def ") || trimmed.starts_with("async def "))
                    && !trimmed.ends_with(':')
                {
                    // Include continuation lines of multi-line method signature (up to 2).
                    for extra in 1..=2 {
                        if idx + extra < block_end && out.len() < max_lines {
                            out.push(lines[idx + extra]);
                            if lines[idx + extra].trim_end().ends_with(':') {
                                idx += extra;
                                break;
                            }
                        }
                    }
                }
            }
        }
        idx += 1;
    }

    if out.len() <= header_end - start + 1 {
        return lines[start..(start + max_lines).min(block_end)].join("\n");
    }
    out.join("\n")
}

fn extract_brace_definition(lines: &[&str], start: usize, max_lines: usize) -> String {
    let scan_limit = (start + 200).min(lines.len());
    let mut brace_depth = 0i32;
    let mut saw_open_brace = false;
    let mut header_end = start;
    let mut block_end = start + 1;

    for (idx, &line) in lines.iter().enumerate().take(scan_limit).skip(start) {
        let prev_saw = saw_open_brace;
        let (opens, closes) = count_braces_outside_strings(line);
        if opens > 0 {
            saw_open_brace = true;
            if !prev_saw {
                header_end = idx;
            }
        }
        brace_depth += opens - closes;
        block_end = idx + 1;

        if saw_open_brace && brace_depth <= 0 {
            break;
        }
        if !saw_open_brace && idx > start && line.trim().is_empty() {
            block_end = idx;
            break;
        }
        if !saw_open_brace && line.trim_end().ends_with(';') {
            break;
        }
    }

    if block_end - start <= max_lines {
        return lines[start..block_end].join("\n");
    }

    // Large struct/impl/trait/class/interface: keep header + depth-1 member signatures.
    let mut out: Vec<&str> = Vec::with_capacity(max_lines);
    for &line in &lines[start..=header_end] {
        if out.len() >= max_lines {
            break;
        }
        out.push(line);
    }

    let mut depth = 0i32;
    for &line in &lines[start..=header_end] {
        let (o, c) = count_braces_outside_strings(line);
        depth += o - c;
    }

    for &line in &lines[(header_end + 1)..block_end] {
        if out.len() >= max_lines {
            break;
        }
        let trimmed = line.trim();
        let (o, c) = count_braces_outside_strings(line);
        if depth == 1 && !is_comment_only(trimmed) && trimmed != "}" && trimmed != "};" {
            let s = strip_declaration_modifiers(trimmed);
            let is_sig = is_scope_header_line(trimmed)
                || s.starts_with("const ")
                || s.starts_with("type ")
                || trimmed.ends_with(',')
                || trimmed.ends_with(';');
            if is_sig {
                out.push(line);
            }
        }
        depth += o - c;
        if depth <= 0 {
            break;
        }
    }

    if out.len() <= header_end - start + 1 {
        return lines[start..(start + max_lines).min(block_end)].join("\n");
    }
    out.join("\n")
}

fn count_braces_outside_strings(line: &str) -> (i32, i32) {
    let mut opens = 0i32;
    let mut closes = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            break;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            '{' => opens += 1,
            '}' => closes += 1,
            _ => {}
        }
    }
    (opens, closes)
}

/// Trims trailing lines that were obviously cut mid-construct (unclosed delimiters,
/// unclosed strings, or dangling incomplete operators/headers) on multi-line completions.
pub fn truncate_incomplete_tail(completion: &str, suffix: &str) -> String {
    if completion.is_empty() || !completion.contains('\n') {
        return completion.to_owned();
    }
    let suffix_first = suffix.lines().next().unwrap_or("").trim();
    let preserve_closing_newline = matches!(suffix_first.chars().next(), Some(')' | ']' | '}'));
    let lines: Vec<&str> = completion.split('\n').collect();
    let mut keep = lines.len();
    let mut trimmed_code_line = false;

    while keep > 1 {
        let last = lines[keep - 1].trim();
        if last.is_empty() {
            keep -= 1;
            continue;
        }
        if is_truncated_tail_line(last, suffix_first) {
            keep -= 1;
            trimmed_code_line = true;
        } else {
            break;
        }
    }

    if !trimmed_code_line && preserve_closing_newline {
        return completion.to_owned();
    }

    lines[..keep].join("\n")
}

fn is_truncated_tail_line(last_trimmed: &str, suffix_first: &str) -> bool {
    // Check unclosed parens/brackets/braces on the trailing line unless suffix closes them.
    let mut parens = 0i32;
    let mut brackets = 0i32;
    let mut braces = 0i32;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escaped = false;

    for ch in last_trimmed.chars() {
        if in_double || in_backtick {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if in_double && ch == '"' {
                in_double = false;
            } else if in_backtick && ch == '`' {
                in_backtick = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '`' => in_backtick = true,
            '(' => parens += 1,
            ')' => parens -= 1,
            '[' => brackets += 1,
            ']' => brackets -= 1,
            '{' => braces += 1,
            '}' => braces -= 1,
            _ => {}
        }
    }

    if in_double || in_backtick {
        return true;
    }
    if (parens > 0 && !suffix_first.starts_with(')'))
        || (brackets > 0 && !suffix_first.starts_with(']'))
    {
        return true;
    }
    // A dangling `{` is normal for opening a block ONLY if suffix continues inside;
    // an isolated cut-off header like `fn foo(` was already caught by `parens > 0`,
    // and an incomplete trailing binary op / dot / keyword is also clearly cut off.
    if braces > 0 && suffix_first.is_empty() {
        return true;
    }
    if last_trimmed.ends_with('.')
        || last_trimmed.ends_with("->")
        || last_trimmed.ends_with("=>")
        || last_trimmed.ends_with('=')
        || last_trimmed.ends_with("&&")
        || last_trimmed.ends_with("||")
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_python_class_and_method_cleanly() {
        let py = "\
class CacheManager:
    def __init__(self, max_size: int):
        self.max_size = max_size
        self.store = {}

    def get(self, key: str):
        return self.store.get(key)

def other():
    pass
";
        let def = extract_definition_at_line("python", py, 1, 18).unwrap();
        assert!(def.contains("class CacheManager:"));
        assert!(def.contains("def get(self, key: str):"));
        assert!(!def.contains("def other()"));
    }

    #[test]
    fn extracts_root_path_parameter_and_return_types() {
        let rs = "\
impl OrderEngine {
    pub fn execute_batch(&self, book: &OrderBook, cfg: &RiskConfig) -> BatchOutcome {
        let a = 1;
        let b = 2;
        let c = 3;
        let d = 4;
        let e = 5;
        let f = 6;
        todo!()
    }
}
";
        let idents = extract_root_path_identifiers(rs, 9);
        assert!(idents.contains("OrderEngine"));
        assert!(idents.contains("OrderBook"));
        assert!(idents.contains("RiskConfig"));
        assert!(idents.contains("BatchOutcome"));
    }

    #[test]
    fn truncates_incomplete_trailing_line() {
        let cleaned = truncate_incomplete_tail("a + b\n}\nfn broken(", "\n");
        assert_eq!(cleaned, "a + b\n}");
    }
}
