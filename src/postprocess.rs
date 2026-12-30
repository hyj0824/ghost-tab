use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::rpc::Position;

pub const DEFAULT_MAX_GHOST_BYTES: usize = 16 * 1024;
pub const DEFAULT_MAX_GHOST_LINES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveGhost {
    pub document: u64,
    pub revision: u64,
    pub position: Position,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhostAdvance {
    /// User typed a strict prefix of the active ghost text; keep the remaining suggestion.
    MatchedRemaining(ActiveGhost),
    /// User typed the entire active ghost text; suggestion is now complete.
    Completed,
    /// Edit did not match the ghost text prefix; clear active ghost.
    Mismatch,
}

impl ActiveGhost {
    /// Mirrors Winc's `Document::follow_ghost` so the plugin stays in sync with the editor
    /// when the user types along an active suggestion.
    pub fn follow_single_insert(
        &self,
        document: u64,
        new_revision: u64,
        insert_pos: Position,
        inserted_raw: &str,
    ) -> GhostAdvance {
        if self.document != document || insert_pos != self.position || inserted_raw.is_empty() {
            return GhostAdvance::Mismatch;
        }
        let inserted = normalize_lf(inserted_raw);
        let Some(rest) = self.text.strip_prefix(&inserted) else {
            return GhostAdvance::Mismatch;
        };
        if rest.is_empty() {
            return GhostAdvance::Completed;
        }
        let new_pos = advance_position(insert_pos, &inserted);
        GhostAdvance::MatchedRemaining(ActiveGhost {
            document,
            revision: new_revision,
            position: new_pos,
            text: rest.to_owned(),
        })
    }
}

pub fn advance_position(pos: Position, inserted_lf: &str) -> Position {
    let mut line = pos.line;
    let mut column = pos.column;
    for ch in inserted_lf.chars() {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    Position { line, column }
}

pub fn normalize_lf(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            chars.next_if_eq(&'\n');
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Cleans raw FIM output before pushing to `winc/setGhostText`.
pub fn clean_completion(
    raw: &str,
    suffix: &str,
    single_line: bool,
    max_bytes: usize,
    max_lines: usize,
) -> Option<String> {
    if raw.is_empty() {
        return None;
    }

    let mut text = normalize_lf(raw);

    // Strip any accidental FIM sentinel tokens some compatible servers leak.
    for token in [
        "<|endoftext|>",
        "<|fim_end|>",
        "<|fim_prefix|>",
        "<|fim_suffix|>",
        "<|fim_middle|>",
        "<|file_sep|>",
        "<|file_separator|>",
        "<|eot_id|>",
        "<EOT>",
        "<｜fim▁end｜>",
        "<｜end▁of▁sentence｜>",
    ] {
        if let Some(idx) = text.find(token) {
            text.truncate(idx);
        }
    }

    if single_line {
        if let Some(nl) = text.find('\n') {
            text.truncate(nl);
        }
    }

    let closer_on_line = suffix_leading_closer(suffix).is_some();

    // Stop runaway repetitive lines (3+ identical consecutive non-empty lines).
    text = truncate_line_repetitions(&text);

    // Never cross past an auto-paired closing delimiter (`)`, `]`, `}`) right after the cursor.
    text = truncate_at_suffix_closer(&text, suffix);

    // Trim overlap against suffix start (both same-line closing tokens and duplicated next line).
    text = trim_suffix_overlap(&text, suffix);

    // Trim trailing blank lines on multi-line suggestions, or keep a newline before an
    // auto-paired closing delimiter on the same line (e.g. `{|}`) so `}` lands on its own line.
    if text.contains('\n') {
        while text.ends_with("\n\n") {
            text.pop();
        }
        if closer_on_line && text.trim_start_matches([' ', '\t']).starts_with('\n') {
            if !text.rsplit('\n').next().unwrap_or("").trim().is_empty() {
                text.push('\n');
            }
        } else if !closer_on_line
            && text.ends_with('\n')
            && text.trim_end_matches('\n').contains('\n')
        {
            text = text.trim_end_matches('\n').to_owned();
        }
    }

    // Enforce Winc ghost text limits.
    text = clamp_ghost_limits(&text, max_bytes, max_lines);

    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Cleans final FIM output and trims any trailing incomplete multi-line construct.
pub fn clean_final_completion(
    raw: &str,
    suffix: &str,
    single_line: bool,
    max_bytes: usize,
    max_lines: usize,
) -> Option<String> {
    let cleaned = clean_completion(raw, suffix, single_line, max_bytes, max_lines)?;
    if single_line || !cleaned.contains('\n') {
        return Some(cleaned);
    }
    let truncated = crate::syntax::truncate_incomplete_tail(&cleaned, suffix);
    if truncated.is_empty() {
        None
    } else {
        Some(truncated)
    }
}

fn truncate_line_repetitions(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < 4 {
        return text.to_owned();
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut repeat_count = 0usize;
    let mut prev: Option<&str> = None;

    for line in lines {
        let trimmed = line.trim();
        if !trimmed.is_empty() && prev == Some(trimmed) {
            repeat_count += 1;
            if repeat_count >= 3 {
                break;
            }
        } else {
            repeat_count = 0;
            prev = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        out.push(line);
    }

    out.join("\n")
}

fn suffix_leading_closer(suffix: &str) -> Option<char> {
    suffix
        .split(['\r', '\n'])
        .next()
        .unwrap_or("")
        .trim_start()
        .chars()
        .next()
        .filter(|c| matches!(c, ')' | ']' | '}'))
}

fn truncate_at_suffix_closer(completion: &str, suffix: &str) -> String {
    let Some(close) = suffix_leading_closer(suffix) else {
        return completion.to_owned();
    };
    let open = match close {
        ')' => '(',
        ']' => '[',
        '}' => '{',
        _ => unreachable!(),
    };
    let mut depth = 0usize;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in completion.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if ch == '"' {
            in_double = true;
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            if depth == 0 {
                let head = &completion[..idx];
                return if head.trim().is_empty() {
                    String::new()
                } else {
                    head.to_owned()
                };
            }
            depth -= 1;
        }
    }
    completion.to_owned()
}

fn trim_suffix_overlap(completion: &str, suffix: &str) -> String {
    if completion.is_empty() || suffix.is_empty() {
        return completion.to_owned();
    }
    let suffix_lf = normalize_lf(suffix);
    let suffix_first_line = suffix_lf.split('\n').next().unwrap_or("");

    // 1. Direct overlap between completion end and the start of suffix (up to 128 bytes),
    //    rejecting any cut that would unbalance delimiters owned by the completion itself
    //    (e.g. `foo()` inside `call(|)` must NOT lose its closing `)`).
    let max_check = completion.len().min(suffix_lf.len()).min(128);
    let mut best_overlap = 0usize;
    for len in (1..=max_check).rev() {
        let cut = completion.len() - len;
        if completion.is_char_boundary(cut)
            && suffix_lf.is_char_boundary(len)
            && completion[cut..] == suffix_lf[..len]
            && trim_preserves_delimiter_balance(completion, cut)
        {
            best_overlap = len;
            break;
        }
    }
    let mut trimmed = if best_overlap > 0 {
        completion[..completion.len() - best_overlap].to_owned()
    } else {
        completion.to_owned()
    };

    // 2. If suffix starts with spaces/tabs before closing delimiters on the same line,
    // also check overlap against `suffix_first_line.trim_start()` when single-line.
    if best_overlap == 0 && !trimmed.contains('\n') {
        let suffix_trimmed = suffix_first_line.trim_start();
        if !suffix_trimmed.is_empty() && suffix_trimmed.len() < suffix_first_line.len() {
            let max_c = trimmed.len().min(suffix_trimmed.len()).min(64);
            for len in (1..=max_c).rev() {
                let cut = trimmed.len() - len;
                if trimmed.is_char_boundary(cut)
                    && suffix_trimmed.is_char_boundary(len)
                    && trimmed[cut..] == suffix_trimmed[..len]
                    && trim_preserves_delimiter_balance(&trimmed, cut)
                {
                    trimmed.truncate(cut);
                    break;
                }
            }
        }
    }

    // 3. Multi-line completion whose last non-empty line duplicates the first non-empty line of suffix.
    if trimmed.contains('\n') {
        let first_non_empty_suffix = suffix_lf.lines().find(|l| !l.trim().is_empty());
        if let Some(next_line) = first_non_empty_suffix {
            if let Some((head, last)) = trimmed.rsplit_once('\n') {
                if !last.trim().is_empty()
                    && last.trim() == next_line.trim()
                    && trim_preserves_delimiter_balance(&trimmed, head.len())
                {
                    trimmed = head.to_owned();
                }
            }
        }
    }

    trimmed
}

/// Returns `true` if truncating `full` at byte offset `cut` does not leave behind
/// more unmatched opening delimiters (`(`, `[`, `{`) or break even double-quote/backtick
/// parity compared to `full`.
fn trim_preserves_delimiter_balance(full: &str, cut: usize) -> bool {
    let remaining = &full[..cut];
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        if unmatched_opens(remaining, open, close) > unmatched_opens(full, open, close) {
            return false;
        }
    }
    for quote in ['"', '`'] {
        let full_count = count_unescaped(full, quote);
        if full_count > 0 && full_count % 2 == 0 && count_unescaped(remaining, quote) % 2 == 1 {
            return false;
        }
    }
    true
}

fn unmatched_opens(s: &str, open: char, close: char) -> usize {
    let mut depth = 0usize;
    let mut in_double = false;
    let mut escaped = false;
    for ch in s.chars() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if ch == '"' {
            in_double = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
        }
    }
    depth
}

fn count_unescaped(s: &str, target: char) -> usize {
    let mut count = 0usize;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == target {
            count += 1;
        }
    }
    count
}

fn clamp_ghost_limits(text: &str, max_bytes: usize, max_lines: usize) -> String {
    let max_lines = max_lines.max(1);
    let mut out = String::with_capacity(text.len().min(max_bytes));
    let mut line_count = 1usize;

    for ch in text.chars() {
        if ch == '\n' {
            if line_count >= max_lines {
                break;
            }
            line_count += 1;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }

    out
}

/// Small bounded LRU cache keyed by prefix tail + suffix head + mode.
pub struct CompletionCache {
    cap: usize,
    entries: HashMap<u64, String>,
    order: VecDeque<u64>,
}

impl CompletionCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn make_key(
        provider: &str,
        base_url: &str,
        model: &str,
        cross_header: &str,
        prefix: &str,
        suffix: &str,
        single_line: bool,
    ) -> u64 {
        let mut h = DefaultHasher::new();
        provider.hash(&mut h);
        base_url.hash(&mut h);
        model.hash(&mut h);
        single_line.hash(&mut h);
        cross_header.len().hash(&mut h);
        cross_header.hash(&mut h);
        tail_slice(prefix, 1024).hash(&mut h);
        head_slice(suffix, 512).hash(&mut h);
        h.finish()
    }

    pub fn get(&mut self, key: u64) -> Option<String> {
        let val = self.entries.get(&key)?.clone();
        if let Some(pos) = self.order.iter().position(|&k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
        Some(val)
    }

    pub fn insert(&mut self, key: u64, value: String) {
        if self.entries.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
            }
        } else if self.entries.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key, value);
        self.order.push_back(key);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

fn tail_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn head_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_suffix_overlap_while_preserving_balanced_delimiters() {
        // Unmatched closing delimiters overlapping suffix ARE trimmed:
        assert_eq!(
            clean_completion("bar);", ");\n}", true, 16384, 64).as_deref(),
            Some("bar")
        );
        assert_eq!(
            clean_completion("foo(bar));", ");\n}", true, 16384, 64).as_deref(),
            Some("foo(bar)")
        );
        assert_eq!(
            clean_completion("foo(bar);", ";\n}", true, 16384, 64).as_deref(),
            Some("foo(bar)")
        );
        assert_eq!(
            clean_completion("hello\";", "\";", true, 16384, 64).as_deref(),
            Some("hello")
        );
        assert_eq!(
            clean_completion("get_bar()", "bar()", true, 16384, 64).as_deref(),
            Some("get_")
        );

        // Balanced delimiters owned by the completion itself MUST be preserved:
        assert_eq!(
            clean_completion("foo()", ")", true, 16384, 64).as_deref(),
            Some("foo()")
        );
        assert_eq!(
            clean_completion("foo(bar)", ");\n}", true, 16384, 64).as_deref(),
            Some("foo(bar)")
        );
        assert_eq!(
            clean_completion("arr[0]", "]", true, 16384, 64).as_deref(),
            Some("arr[0]")
        );
        assert_eq!(
            clean_completion("\"ok\"", "\"", true, 16384, 64).as_deref(),
            Some("\"ok\"")
        );

        // Duplicate next line on multi-line completion is still trimmed:
        assert_eq!(
            clean_completion("let a = 1;\nreturn a;", "\nreturn a;\n}", false, 16384, 64)
                .as_deref(),
            Some("let a = 1;")
        );

        // Auto-paired closing delimiters on the same line: never cross past them, never strip
        // inner block closers, and keep a trailing newline before `{|}`:
        assert_eq!(
            clean_completion(") {\n    dfn[u] = ++tim;\n}", ")\n", false, 16384, 64),
            None
        );
        assert_eq!(
            clean_completion("int u) {\n    dfn[u] = ++tim;\n}", ")\n", false, 16384, 64)
                .as_deref(),
            Some("int u")
        );
        let inner = "\n    for (int v : g[u]) {\n        dfs1(v, u);\n    }";
        assert_eq!(
            clean_final_completion(inner, "}\n", false, 16384, 64).as_deref(),
            Some("\n    for (int v : g[u]) {\n        dfs1(v, u);\n    }\n")
        );
    }

    #[test]
    fn enforces_limits_and_strips_fim_sentinels() {
        assert_eq!(
            clean_completion("first\nsecond\nthird", "", true, 16384, 64).as_deref(),
            Some("first")
        );
        assert_eq!(
            clean_completion("a\nb\nc\nd", "", false, 16384, 2).as_deref(),
            Some("a\nb")
        );
        assert_eq!(
            clean_completion("let x = 1;<|fim_middle|>garbage", "", true, 16384, 64).as_deref(),
            Some("let x = 1;")
        );
        assert_eq!(
            clean_completion("return ok<|eot_id|>", "", true, 16384, 64).as_deref(),
            Some("return ok")
        );
        assert_eq!(
            clean_completion("foo()<|file_separator|>bar", "", false, 16384, 64).as_deref(),
            Some("foo()")
        );
        assert_eq!(
            clean_completion("bar()<EOT>trailing", "", true, 16384, 64).as_deref(),
            Some("bar()")
        );
    }

    #[test]
    fn active_ghost_follows_typed_prefix() {
        let ghost = ActiveGhost {
            document: 1,
            revision: 5,
            position: Position { line: 2, column: 4 },
            text: "foo\n  bar".to_owned(),
        };
        let adv = ghost.follow_single_insert(1, 6, Position { line: 2, column: 4 }, "fo");
        assert_eq!(
            adv,
            GhostAdvance::MatchedRemaining(ActiveGhost {
                document: 1,
                revision: 6,
                position: Position { line: 2, column: 6 },
                text: "o\n  bar".to_owned(),
            })
        );
    }

    #[test]
    fn cache_key_distinguishes_cross_header_and_provider_even_on_long_prefix() {
        let long_prefix = "x".repeat(2048);
        let k1 = CompletionCache::make_key(
            "deepseek",
            "https://api.deepseek.com/beta",
            "deepseek-flash",
            "// File: a.rs\nstruct A;\n",
            &long_prefix,
            "",
            false,
        );
        let k2 = CompletionCache::make_key(
            "deepseek",
            "https://api.deepseek.com/beta",
            "deepseek-flash",
            "// File: a.rs\nstruct A { pub x: i32 }\n",
            &long_prefix,
            "",
            false,
        );
        let k3 = CompletionCache::make_key(
            "custom",
            "http://localhost:8000/v1",
            "deepseek-flash",
            "// File: a.rs\nstruct A;\n",
            &long_prefix,
            "",
            false,
        );
        assert_ne!(
            k1, k2,
            "updated cross-file header must invalidate cache key"
        );
        assert_ne!(k1, k3, "different provider/base_url must not collide");
    }
}
