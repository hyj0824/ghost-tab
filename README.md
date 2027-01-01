<p align="center">
  <img src="./icons/ghost-tab.svg" width="52" height="52" alt="GhostTab icon" />
</p>

<h1 align="center">GhostTab</h1>

<p align="center">
  Fast, lightweight Copilot-like Tab completion powered by FIM for <a href="https://github.com/DEEIX-AI/Winc">Winc</a> (<code>&gt;= 0.4.0</code>).
</p>

<p align="center">
  <a href="https://github.com/hyj0824/ghost-tab/actions/workflows/ci.yml"><img src="https://github.com/hyj0824/ghost-tab/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT" /></a>
</p>

<p align="center">
  <a href="./README.zh-CN.md">中文文档</a> · <a href="./plugins/ghost-tab/README.md">Plugin Package</a> · <a href="./plugins/ghost-tab/CHANGELOG.md">Changelog</a> · <a href="./CONTRIBUTING.md">Contributing</a>
</p>

<p align="center">
  <img src="./assets/demo.gif" width="840" alt="GhostTab inline Tab completion demo in Winc" />
</p>

## Highlights

- **Multi-Provider & Offline Ready**: Built-in support for **DeepSeek FIM**, **Mistral Codestral**, **Ollama (Local)**, and any OpenAI-compatible FIM endpoint.
- **Cross-File Context & KV-Cache Friendly**: Combines Winc's native LSP definitions (`typeDefinition` / `definition` / `hover`), open tabs, and workspace-bounded imports with epoch-pinned, 32-line aligned prompts to keep consecutive keystrokes fast and cache-friendly.
- **Privacy First**: API keys live in your system keychain (`winc/getSecret`), sensitive files are blocked automatically across every code path, and `.ghosttabignore` lets each repository customize rules.

## Installation

In Winc (`>= 0.4.0`):

1. Open **Settings → Plugins → Add Plugin → Install from Git** and enter:
   ```text
   https://github.com/hyj0824/ghost-tab
   ```
2. Approve the requested permissions (`file`, `edit`, and `.winc-bin/ghost-tab`). Winc automatically downloads and verifies the prebuilt binary for your platform.
3. Open **GhostTab** settings and enter your API Key (**DeepSeek** / **Codestral**), or switch **Provider** to **Ollama (Local)** for 100% offline use.

## Shortcuts & Status Bar

| Action | Windows / Linux | macOS | Notes |
| --- | --- | --- | --- |
| Accept suggestion | `Tab` | `Tab` | Native Winc ghost-text acceptance |
| Dismiss suggestion | `Esc` | `Esc` | Also cancels any in-flight stream |
| Trigger completion now | `Alt+\` | `Option+\` | Bypasses disabled languages, local cache, and error cooldown |
| Pause / resume auto completion | `Alt+Shift+I` | `Option+Shift+I` | Or click `GhostTab` in the status bar |

**Status Bar Behavior**:
- **Hover** over `GhostTab` to inspect the active provider/model, session request count, local cache hits, and KV cache hit rate.
- **Click** `GhostTab` to pause/resume. When a configuration issue (`No Key`, `No URL`, `No Model`), protected file (`Protected`), or API error is active, clicking shows details (and clears retry cooldown for errors) instead of pausing.

## Providers & Settings

| Provider | Default Endpoint | Default Model | API Key |
| --- | --- | --- | --- |
| `deepseek` *(default)* | `https://api.deepseek.com/beta/completions` | `deepseek-flash` | Required |
| `codestral` | `https://api.mistral.ai/v1/fim/completions` | `codestral-latest` | Required |
| `ollama` | `http://localhost:11434/api/generate` | `qwen2.5-coder:7b` | Not required |
| `custom` | User-specified *(required)* | User-specified *(required)* | Optional |

- **Ollama**: Leave `Base URL` empty for `http://localhost:11434` (`/api/generate` is appended automatically). Full URLs ending in `/api/generate` or `/completions` are used as-is.
- **Custom**: Both `Base URL` and `Model` are required. Base URLs such as `https://api.example.com/v1` automatically append `/completions`; full URLs ending in `/completions` or `/api/generate` are used as-is.

| Setting | Default | Description |
| --- | --- | --- |
| `provider` | `deepseek` | Completion backend (`deepseek`, `codestral`, `ollama`, `custom`) |
| `deepseekApiKey` / `codestralApiKey` / `customApiKey` | *(keychain)* | Stored separately per provider in your system keychain via `winc/getSecret` (only the active provider's field is shown; Ollama never reads or sends an API key) |
| `baseUrl` | `""` | Custom endpoint URL or non-default Ollama host |
| `model` | `""` | Optional model override (required for `custom`) |
| `contextSize` | `balanced` | `compact`, `balanced`, or `large` context & max completion length preset |
| `multiline` | `true` | Allow multi-line suggestions at line end or blank lines |
| `debounceMs` | `250` | Typing pause before requesting completion (`50`–`3000` ms) |
| `disabledLanguages` | `markdown,plaintext` | Comma-separated language IDs where auto-trigger is skipped |

## Privacy, Permissions & `.ghosttabignore`

### Permissions

- `file` — Reads open/imported files in the workspace (and read-only definitions returned by your active LSP) for cross-file context.
- `edit` — Required by Winc for `winc/setGhostText` inline suggestions (GhostTab never writes to files directly; text is only inserted when you press `Tab`).
- `process` (`.winc-bin/ghost-tab`) — Runs the local GhostTab Rust completion engine over stdio JSON-RPC.

### Built-in Sensitive File Protection

GhostTab automatically skips sensitive paths across all code paths (active editing, open tabs, workspace-bounded local imports, and LSP definition/hover lookups — if an LSP definition points to a protected or ignored file, hover fallback is also skipped):

- `.env`, `.env.*`, `*.env`, `.envrc`, `.npmrc`, `.netrc`, `.pypirc`
- Private keys & certificates (`id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`, `*.pem`, `*.key`, `*.p8`, `*.p12`, `*.pfx`, `*.jks`, `*.keystore`, `*.kdbx`, `*.crt`, `*.der`)
- Config/data/script files containing `secret`, `credential`, `private_key`, `privatekey`, or `passwd` (normal source files like `src/secret_manager.rs` are not falsely blocked)
- Internal & dependency directories (`.git/`, `.ssh/`, `.aws/`, `.gnupg/`, `node_modules/`, `target/`, `.venv/`, `venv/`)

Disk-based import scanning is **fail-closed** and restricted strictly to the workspace root (or the current file's directory when no workspace is open). When editing a protected file, the status bar shows `GhostTab: Protected` and zero code leaves your machine.

### Per-Project `.ghosttabignore`

Add a `.ghosttabignore` file to your workspace root to customize rules per repository (reloaded automatically on save):

```gitignore
# Skip internal or proprietary files in this repository
*.internal.ts
config/prod/
src/**/private_*.rs

# Re-allow a built-in rule with leading `!`
!config/secrets.example.yaml
```

## Troubleshooting

- **Status bar shows `No Key` / `No URL` / `No Model`**: Click the status bar item for details, then update **Settings → Plugins → GhostTab** (or switch **Provider** to **Ollama (Local)**).
- **Ollama times out on first completion**: Ensure `ollama serve` is running and the model is pulled (`ollama pull qwen2.5-coder:7b`). Cold-loading models into VRAM can take a few seconds (GhostTab uses a 35s read timeout).
- **No auto-completion in Markdown or plain text**: `markdown,plaintext` are skipped by default. Press `Alt+\` (`Option+\`) to trigger on demand or edit `Disabled Languages`.
- **Debug logs**: GhostTab only logs `warn` and `error` by default. Enable verbose diagnostics with:
  ```bash
  GHOST_TAB_LOG=debug winc .
  ```
  Supported levels: `error`, `warn` *(default)*, `debug`.

## Contributing & Development

See [CONTRIBUTING.md](./CONTRIBUTING.md) for local build instructions, architecture overview, and how to add language support.

## License

[MIT](./LICENSE)
