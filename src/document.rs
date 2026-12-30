use std::collections::HashMap;
use std::path::PathBuf;

use ropey::Rope;
use serde_json::Value;

use crate::rpc::Position;

/// Align prefix start line to a 32-line block boundary so consecutive keystrokes
/// within the same function/block grow the prompt strictly append-only while keeping
/// prefix size strictly within `max_prefix_chars`, maximizing DeepSeek's KV Context Cache
/// hit rate (~50x cheaper input).
pub const PREFIX_ALIGN_LINES: usize = 32;

#[derive(Debug, Clone)]
pub struct TextChange {
    pub start: Position,
    pub end: Position,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct DocumentState {
    pub id: u64,
    pub revision: u64,
    pub path: Option<PathBuf>,
    pub name: String,
    pub language: String,
    pub read_only: bool,
    pub rope: Rope,
    pub desynced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FimContext {
    pub prefix: String,
    pub suffix: String,
    pub single_line: bool,
    pub current_file_prefix_start_line: usize,
}

impl DocumentState {
    pub fn display_path(&self, workspace_root: Option<&std::path::Path>) -> String {
        if let Some(ref p) = self.path {
            if let Some(root) = workspace_root {
                if let Ok(rel) = p.strip_prefix(root) {
                    return rel.to_string_lossy().replace('\\', "/");
                }
            }
            return p.to_string_lossy().replace('\\', "/");
        }
        self.name.clone()
    }

    pub fn position_to_char(&self, pos: Position) -> Option<usize> {
        let line_idx = pos.line.checked_sub(1)?;
        if line_idx >= self.rope.len_lines() {
            return None;
        }
        let line_start = self.rope.line_to_char(line_idx);
        let line = self.rope.line(line_idx);
        let max_col = line_content_chars(line);
        let col_offset = pos.column.checked_sub(1)?;
        if col_offset > max_col {
            if col_offset <= line.len_chars() {
                return Some((line_start + col_offset).min(self.rope.len_chars()));
            }
            return None;
        }
        Some((line_start + col_offset).min(self.rope.len_chars()))
    }

    pub fn apply_full_text(&mut self, revision: u64, text: &str) {
        self.rope = Rope::from_str(text);
        self.revision = revision;
        self.desynced = false;
    }

    /// Applies incremental changes. Returns `false` if baseRevision mismatched or a range was invalid.
    pub fn apply_changes(
        &mut self,
        revision: u64,
        base_revision: Option<u64>,
        changes: &[TextChange],
    ) -> bool {
        if let Some(base) = base_revision {
            if base != self.revision {
                self.desynced = true;
                return false;
            }
        }
        for change in changes {
            let Some(start) = self.position_to_char(change.start) else {
                self.desynced = true;
                return false;
            };
            let Some(end) = self.position_to_char(change.end) else {
                self.desynced = true;
                return false;
            };
            if start > end {
                self.desynced = true;
                return false;
            }
            if start < end {
                self.rope.remove(start..end);
            }
            if !change.text.is_empty() {
                self.rope.insert(start, &change.text);
            }
        }
        self.revision = revision;
        self.desynced = false;
        true
    }

    /// Extracts prefix & suffix around `pos` with 32-line KV-cache-friendly prefix alignment,
    /// top-of-file import preservation on long files, and smart mid-line single-line detection.
    pub fn extract_fim_context(
        &self,
        pos: Position,
        max_prefix_chars: usize,
        max_suffix_chars: usize,
        allow_multiline: bool,
    ) -> Option<FimContext> {
        let cursor = self.position_to_char(pos)?;
        let total = self.rope.len_chars();

        let (prefix_start, start_line, preserved_imports) = if cursor <= max_prefix_chars {
            (0, 0, String::new())
        } else {
            let initial_raw_start = cursor - max_prefix_chars;
            let initial_raw_line = self.rope.char_to_line(initial_raw_start);
            let max_import_chars = (max_prefix_chars / 5).clamp(256, 2048);
            let imports = extract_top_imports(&self.rope, initial_raw_line, max_import_chars);
            let body_budget = if imports.is_empty() {
                max_prefix_chars
            } else {
                max_prefix_chars.saturating_sub(imports.chars().count() + 1)
            };

            if cursor <= body_budget {
                (0, 0, String::new())
            } else {
                let raw_start = cursor - body_budget;
                let raw_line = self.rope.char_to_line(raw_start);
                let aligned_line = (raw_line.div_ceil(PREFIX_ALIGN_LINES) * PREFIX_ALIGN_LINES)
                    .min(self.rope.char_to_line(cursor));
                let aligned_start = self.rope.line_to_char(aligned_line);
                let (ps, sl) =
                    if aligned_start <= cursor && cursor - aligned_start >= body_budget / 2 {
                        (aligned_start, aligned_line)
                    } else {
                        (raw_start, raw_line)
                    };
                if sl == 0 {
                    (0, 0, String::new())
                } else {
                    let final_imports = extract_top_imports(&self.rope, sl, max_import_chars);
                    (ps, sl, final_imports)
                }
            }
        };

        let suffix_end = (cursor + max_suffix_chars).min(total);

        let body_prefix = self.rope.slice(prefix_start..cursor).to_string();
        let prefix = if preserved_imports.is_empty() {
            body_prefix
        } else {
            format!("{preserved_imports}\n{body_prefix}")
        };
        let suffix = self.rope.slice(cursor..suffix_end).to_string();

        let line_idx = self.rope.char_to_line(cursor);
        let line_start = self.rope.line_to_char(line_idx);
        let line = self.rope.line(line_idx);
        let col = cursor - line_start;
        let line_str = line.to_string();
        let line_trimmed_eol = line_str.trim_end_matches(['\r', '\n']);
        let after_cursor_on_line: String = line_trimmed_eol.chars().skip(col).collect();

        let single_line = !allow_multiline || !after_cursor_on_line.trim().is_empty();

        Some(FimContext {
            prefix,
            suffix,
            single_line,
            current_file_prefix_start_line: start_line,
        })
    }
}

fn extract_top_imports(rope: &Rope, before_line: usize, max_chars: usize) -> String {
    if before_line == 0 || max_chars == 0 {
        return String::new();
    }
    let scan_end = before_line.min(120).min(rope.len_lines());
    let mut out = String::new();
    let mut used_chars = 0usize;
    let mut in_multiline_import = false;
    let mut paren_depth = 0i32;
    let mut brace_depth = 0i32;

    for idx in 0..scan_end {
        let raw_line = rope.line(idx).to_string();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();

        let take = if in_multiline_import {
            true
        } else {
            is_import_header_line(trimmed)
        };

        if take {
            let line_chars = line.chars().count() + 1;
            if used_chars + line_chars > max_chars {
                break;
            }
            out.push_str(line);
            out.push('\n');
            used_chars += line_chars;

            for ch in trimmed.chars() {
                match ch {
                    '(' => paren_depth += 1,
                    ')' => paren_depth -= 1,
                    '{' => brace_depth += 1,
                    '}' => brace_depth -= 1,
                    _ => {}
                }
            }
            let open_delim = paren_depth > 0 || brace_depth > 0 || trimmed.ends_with('\\');
            in_multiline_import = open_delim;
            if !in_multiline_import {
                paren_depth = 0;
                brace_depth = 0;
            }
        }
    }

    out
}

fn is_import_header_line(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    trimmed.starts_with("import ")
        || trimmed.starts_with("import{")
        || trimmed.starts_with("import(")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("pub(crate) use ")
        || trimmed.starts_with("extern crate ")
        || trimmed.starts_with("#include ")
        || trimmed.starts_with("using ")
        || trimmed.starts_with("package ")
        || trimmed.starts_with("require(")
        || (trimmed.starts_with("const ") && trimmed.contains("require("))
        || (trimmed.starts_with("export ") && trimmed.contains(" from "))
}

fn line_content_chars(line: ropey::RopeSlice<'_>) -> usize {
    let mut len = line.len_chars();
    if len > 0 && line.char(len - 1) == '\n' {
        len -= 1;
        if len > 0 && line.char(len - 1) == '\r' {
            len -= 1;
        }
    } else if len > 0 && line.char(len - 1) == '\r' {
        len -= 1;
    }
    len
}

#[derive(Default)]
pub struct DocumentStore {
    docs: HashMap<u64, DocumentState>,
}

impl DocumentStore {
    pub fn open_from_params(&mut self, params: &Value) -> Option<u64> {
        let id = params.get("document")?.as_u64()?;
        let revision = params.get("revision")?.as_u64()?;
        let text = params.get("text")?.as_str()?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let path = params
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let language = params
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("plaintext")
            .to_owned();
        let read_only = params
            .get("readOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        self.docs.insert(
            id,
            DocumentState {
                id,
                revision,
                path,
                name,
                language,
                read_only,
                rope: Rope::from_str(text),
                desynced: false,
            },
        );
        Some(id)
    }

    pub fn insert_state(&mut self, doc: DocumentState) {
        self.docs.insert(doc.id, doc);
    }

    pub fn close(&mut self, id: u64) {
        self.docs.remove(&id);
    }

    pub fn get(&self, id: u64) -> Option<&DocumentState> {
        self.docs.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut DocumentState> {
        self.docs.get_mut(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &DocumentState)> {
        self.docs.iter()
    }
}

pub fn parse_changes(value: &Value) -> Option<Vec<TextChange>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let start = Position::from_json(item.get("start")?)?;
        let end = Position::from_json(item.get("end")?)?;
        let text = item.get("text")?.as_str()?.to_owned();
        out.push(TextChange { start, end, text });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handles_unicode_incremental_edits_and_positions() {
        let mut store = DocumentStore::default();
        let id = store
            .open_from_params(&json!({
                "document": 7,
                "revision": 1,
                "name": "demo.rs",
                "language": "rust",
                "readOnly": false,
                "text": "let s = \"你好🚀\";\nlet x = 1;\n"
            }))
            .unwrap();
        let doc = store.get_mut(id).unwrap();

        assert_eq!(
            doc.position_to_char(Position {
                line: 1,
                column: 12
            }),
            Some(11)
        );
        let ok = doc.apply_changes(
            2,
            Some(1),
            &[TextChange {
                start: Position {
                    line: 1,
                    column: 13,
                },
                end: Position {
                    line: 1,
                    column: 13,
                },
                text: "世界".to_owned(),
            }],
        );
        assert!(ok);
        assert_eq!(
            doc.rope.to_string(),
            "let s = \"你好🚀世界\";\nlet x = 1;\n"
        );
    }

    #[test]
    fn detects_single_line_when_mid_line_code_follows() {
        let mut store = DocumentStore::default();
        let id = store
            .open_from_params(&json!({
                "document": 1,
                "revision": 0,
                "name": "a.rs",
                "language": "rust",
                "text": "fn foo(x: i32) {\n    bar()\n}\n"
            }))
            .unwrap();
        let doc = store.get(id).unwrap();

        let ctx_eol = doc
            .extract_fim_context(
                Position {
                    line: 2,
                    column: 10,
                },
                4096,
                1024,
                true,
            )
            .unwrap();
        assert!(!ctx_eol.single_line);

        let ctx_before_closing = doc
            .extract_fim_context(Position { line: 2, column: 9 }, 4096, 1024, true)
            .unwrap();
        assert!(ctx_before_closing.single_line);

        let ctx_mid = doc
            .extract_fim_context(Position { line: 1, column: 4 }, 4096, 1024, true)
            .unwrap();
        assert!(ctx_mid.single_line);
    }

    #[test]
    fn aligns_prefix_start_for_cache_stability() {
        let mut lines = String::new();
        for i in 0..160 {
            lines.push_str(&format!("let var_{i:03} = {i};\n"));
        }
        let mut store = DocumentStore::default();
        let id = store
            .open_from_params(&json!({
                "document": 1,
                "revision": 0,
                "name": "big.rs",
                "language": "rust",
                "text": lines
            }))
            .unwrap();
        let doc = store.get(id).unwrap();

        let ctx1 = doc
            .extract_fim_context(
                Position {
                    line: 140,
                    column: 1,
                },
                1200,
                200,
                true,
            )
            .unwrap();
        let ctx2 = doc
            .extract_fim_context(
                Position {
                    line: 141,
                    column: 1,
                },
                1200,
                200,
                true,
            )
            .unwrap();

        assert_eq!(
            ctx1.current_file_prefix_start_line,
            ctx2.current_file_prefix_start_line
        );
        assert_eq!(ctx1.prefix.lines().next(), ctx2.prefix.lines().next());
        assert!(
            ctx1.prefix.chars().count() <= 1200,
            "aligned prefix must stay within max_prefix_chars budget (got {})",
            ctx1.prefix.chars().count()
        );
    }

    #[test]
    fn preserves_top_imports_when_long_file_truncates_prefix() {
        let mut text = String::from(
            "import os\nfrom myapp.models import (\n    OrderRequest,\n    OrderStatus,\n)\n\n",
        );
        for i in 0..200 {
            text.push_str(&format!("def helper_{i:03}(x):\n    return x + {i}\n\n"));
        }
        let mut store = DocumentStore::default();
        let id = store
            .open_from_params(&json!({
                "document": 2,
                "revision": 0,
                "name": "service.py",
                "language": "python",
                "text": text
            }))
            .unwrap();
        let doc = store.get(id).unwrap();
        let last_line = doc.rope.len_lines().saturating_sub(1);
        let ctx = doc
            .extract_fim_context(
                Position {
                    line: last_line,
                    column: 1,
                },
                1500,
                200,
                true,
            )
            .unwrap();

        assert!(ctx.current_file_prefix_start_line > 0);
        assert!(ctx.prefix.contains("import os"));
        assert!(ctx.prefix.contains("OrderRequest"));
        assert!(ctx.prefix.contains("OrderStatus"));
        assert!(ctx.prefix.chars().count() <= 1500);
    }
}
