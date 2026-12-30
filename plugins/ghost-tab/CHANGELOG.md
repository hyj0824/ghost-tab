# Changelog

## 0.3.2

### Improvements & Fixes
- **Yield `Tab` to Attached LSP Completions**: On documents with an active LSP server, GhostTab now suppresses auto-triggering and clears leftover ghost text when typing member/path triggers (`.`, `:`, `->`) or single-character identifier prefixes so it no longer competes with LSP completion popups for `Tab`. Structural boundaries (`\n`, `(`, `{`, `=`, `,`, space) and manual `Alt+\` / `Option+\` triggers remain responsive, and initial LSP re-probe cooldown is shortened from 30s to 5s.
- **Auto-Paired Delimiter & Multi-Line Block Handling**: Completions now stop strictly before an unmatched closing delimiter (`)`, `]`, `}`) already sitting after the cursor on the same line, preserve inner block closing braces during suffix deduplication, keep a clean trailing newline before auto-paired `{|}` / `(|)` / `[|]`, recognize auto-paired `"{}"` / `"()"` as fast triggers, and clear `awaiting_selection_for` on `winc/ghostTextAccepted`.
- **More Reliable `.ghosttabignore` Reload & Windows Compatibility**: `.ghosttabignore` hot reload now compares file content directly instead of relying on `mtime`, and Windows builds statically link the MSVC CRT (`+crt-static`) to avoid missing `VCRUNTIME140.dll` errors.

## 0.3.1

### Security & Fixes
- **Isolated Per-Provider API Keys**: Replaced the shared `apiKey` secret with separate provider-scoped keychain entries (`deepseekApiKey`, `codestralApiKey`, `customApiKey`), showing only the active provider's single API Key input in settings. Switching providers immediately clears the previous key, cancels in-flight requests, ignores delayed replies from prior providers, and **Ollama** never reads or sends any API key.
- **LSP Hover Protection for Ignored/Sensitive Files**: Paired `textDocument/typeDefinition` and `textDocument/definition` lookups now both finish before deciding on a `textDocument/hover` fallback; whenever any resolved definition points to a built-in sensitive or `.ghosttabignore`-ignored file, `hover` fallback is skipped so literal constant values (e.g. TypeScript `const`) cannot leak. Cached LSP definitions are also cleared on workspace changes and `.ghosttabignore` reloads.
- **Cleanup**: Removed unused `language`/`prefix` clones from `WorkerEvent::Done`, deduplicated declaration modifier stripping, and streamlined the unit test suite.

## 0.3.0

### Highlights
- **Lean, Pure-Rust Engine**: Replaced the 5 bundled Tree-sitter C grammar dependencies (`src/syntax.rs`) with a lightweight, zero-C-grammar universal scope/definition extractor (~4x faster cross-file retrieval, ~50% smaller binary, uniform support across all languages) and removed the internal benchmark sub-crate from the plugin repository.
- **Per-Project `.ghosttabignore` & Smarter Privacy**: Added gitignore-style `.ghosttabignore` support with hot reload and immediate cache/pinned-header invalidation. Narrowed built-in keyword blocking to config/data/script files so normal source files like `src/secret_manager.rs` are not falsely locked out.
- **Streamlined Settings & Runtime i18n**: Simplified settings from 13 raw knobs to 8 controls with 3-tier `contextSize` presets (`compact` / `balanced` / `large`, `max_tokens` `128 / 256 / 512`), localized `optionLabels`, runtime `zh-CN` / `en-US` status bar & notices driven by Winc's `locale`, and macOS `Option` shortcut labels.
- **Full 6-Platform Native Binaries**: Added `linux-arm64` and `windows-arm64` to the automated cross-platform release matrix alongside `macos-arm64`, `macos-x64`, `linux-x64`, and `windows-x64` (built on Ubuntu 22.04 and macOS 12 deployment target for wide compatibility).

### Fixes & Improvements
- Fixed stale partial ghost text remaining visible if final completion cleanup/truncation produces an empty result.
- Fixed expired transient error cooldowns (`CooldownUntil`) continuing to show an error or hijack status bar clicks instead of toggling pause.
- Unified pause/resume cleanly on the status bar button / `Alt+Shift+I` (removing the conflicting legacy `enabled` setting) and removed main-plugin API key environment-variable fallbacks so credentials strictly come from Winc's keychain (`winc/getSecret`).
- Added bounded keychain refresh recovery when an API key is saved after startup or replaced after a `401` error, and improved `No Key` guidance to highlight Ollama (Local).
- Replaced fragile hardcoded USD cost estimates in the status bar tooltip with factual session metrics (requests, local hits, KV cache hit rate), unified SSE and Ollama NDJSON streaming loops, and refactored the core state machine into `src/engine/`.
- Updated CI and Release workflows with `plugin.json` version parity checks, cleaner release assets (`ghost-tab-bin-*.zip` + `SHA256SUMS.txt`), and GitHub Issue / PR templates.

## 0.2.0

### Highlights
- Rebranded to **GhostTab** (`ghost-tab`) with a minimalist monochrome linear SVG icon (`icons/ghost-tab.svg`) and status bar toggle button.
- Added built-in multi-provider FIM support: **DeepSeek FIM Beta** (`deepseek-flash`), **Mistral Codestral** (`codestral-latest`), **local Ollama** (`qwen2.5-coder:7b`), and **Custom** OpenAI-compatible endpoints.
- Added cross-file context engine: Winc native LSP (`typeDefinition` / `definition` / `hover` fallback), Okapi BM25 sliding-window retrieval, and workspace-bounded local import resolution.
- Added Epoch-Pinned cross-file prefix + **32-line** block alignment for high KV Context Cache hit rates, adaptive debounce, tight single-line output caps (`max_tokens <= 48`), bounded stream drain preserving trailing `usage` & HTTP keep-alive, and live session telemetry in the status bar tooltip.

## 0.1.0

- Initial release with native Winc ghost-text inline completion (`winc/setGhostText`, protocol revision 47+).
