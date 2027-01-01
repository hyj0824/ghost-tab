<p align="center">
  <img src="./icons/ghost-tab.svg" width="52" height="52" alt="GhostTab 图标" />
</p>

<h1 align="center">GhostTab 幽灵补全</h1>

<p align="center">
  面向 <a href="https://github.com/DEEIX-AI/Winc">Winc</a>（<code>&gt;= 0.4.0</code>）的高速轻量类 Copilot FIM 行内 Tab 补全插件。
</p>

<p align="center">
  <a href="https://github.com/hyj0824/ghost-tab/actions/workflows/ci.yml"><img src="https://github.com/hyj0824/ghost-tab/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT" /></a>
</p>

<p align="center">
  <a href="./README.md">English</a> · <a href="./plugins/ghost-tab/README.zh-CN.md">插件包文档</a> · <a href="./plugins/ghost-tab/CHANGELOG.md">更新日志</a> · <a href="./CONTRIBUTING.md">贡献指南</a>
</p>

<p align="center">
  <img src="./assets/demo.gif" width="840" alt="GhostTab 在 Winc 中的行内 Tab 补全演示" />
</p>

## 核心特性

- **多服务商与离线本地运行**：内置支持 **DeepSeek FIM**、**Mistral Codestral**、**Ollama（本地）** 以及任意 OpenAI 兼容 FIM 接口。
- **跨文件上下文与 KV Cache 优化**：结合 Winc 原生 LSP 精确定义（`typeDefinition` / `definition` / `hover`）、已打开标签页与工作区本地导入，配合前缀固化与 32 行对齐，让连续打字快速响应并最大化命中服务端 KV 缓存。
- **隐私优先**：API Key 由系统钥匙串管理（`winc/getSecret`），全链路自动拦截敏感文件，并支持项目级 `.ghosttabignore` 自定义规则。

## 安装与配置

在 Winc（`>= 0.4.0`）中：

1. 打开 **设置 → 插件 → 添加插件 → 从 Git 安装**，输入：
   ```text
   https://github.com/hyj0824/ghost-tab
   ```
2. 批准所需权限（`file`、`edit` 与 `.winc-bin/ghost-tab`），Winc 会自动下载并校验对应平台的预编译程序。
3. 打开 **GhostTab** 设置，填入 API Key（**DeepSeek** / **Mistral Codestral**），或将 **服务商** 切换为 **Ollama（本地）** 离线使用。

## 快捷键与状态栏

| 操作 | Windows / Linux | macOS | 说明 |
| --- | --- | --- | --- |
| 接受建议 | `Tab` | `Tab` | Winc 原生幽灵文本接受 |
| 取消建议 | `Esc` | `Esc` | 同时中止进行中的流式请求 |
| 手动触发补全 | `Alt+\` | `Option+\` | 绕过禁用语言、本地缓存与错误冷却 |
| 暂停 / 恢复自动补全 | `Alt+Shift+I` | `Option+Shift+I` | 或点击状态栏 `GhostTab` |

**状态栏交互**：
- **悬停** `GhostTab` 可查看当前服务商/模型、会话请求数、本地缓存命中与服务端 KV 缓存命中率。
- **点击** `GhostTab` 可暂停/恢复；处于配置缺失（`缺少密钥` / `缺少地址` / `缺少模型`）、敏感文件（`已保护`）或接口报错状态时，点击会显示详情（报错状态同时重置冷却）而不会误暂停。

## 服务商与设置项

| 服务商 | 默认接口地址 | 默认模型 | API Key |
| --- | --- | --- | --- |
| `deepseek`（默认） | `https://api.deepseek.com/beta/completions` | `deepseek-flash` | 必填 |
| `codestral` | `https://api.mistral.ai/v1/fim/completions` | `codestral-latest` | 必填 |
| `ollama` | `http://localhost:11434/api/generate` | `qwen2.5-coder:7b` | 不需要 |
| `custom` | 用户填写（必填） | 用户填写（必填） | 可选 |

- **Ollama**：`接口地址` 留空默认使用 `http://localhost:11434`（自动拼接 `/api/generate`）；以 `/api/generate` 或 `/completions` 结尾的完整地址原样使用。
- **自定义接口（`custom`）**：`接口地址` 与 `模型` 均为必填；填写如 `https://api.example.com/v1` 会自动拼接 `/completions`，以 `/completions` 或 `/api/generate` 结尾的完整地址原样使用。

| 设置项 | 默认值 | 说明 |
| --- | --- | --- |
| `provider` | `deepseek` | 补全后端（`deepseek` / `codestral` / `ollama` / `custom`） |
| `deepseekApiKey` / `codestralApiKey` / `customApiKey` | *（系统钥匙串）* | 按服务商分别保存在系统钥匙串中（界面仅显示当前服务商的单一输入框；Ollama 不读取也不发送任何密钥） |
| `baseUrl` | `""` | 自定义接口地址或非默认 Ollama 地址 |
| `model` | `""` | 可选覆盖默认模型（`custom` 模式必填） |
| `contextSize` | `balanced` | `compact` / `balanced` / `large` 三档上下文与最大补全长度预设 |
| `multiline` | `true` | 在行尾或空行允许多行补全建议 |
| `debounceMs` | `250` | 停止输入后等待发起补全的防抖时长（`50`–`3000` ms） |
| `disabledLanguages` | `markdown,plaintext` | 逗号分隔的语言标识，自动补全将跳过这些语言 |

## 隐私、权限与 `.ghosttabignore`

### 权限说明

- `file`：读取工作区内已打开/导入的源码文件（以及当前 LSP 返回的只读定义）用于构建跨文件上下文。
- `edit`：Winc 要求 `winc/setGhostText` 行内幽灵文本具备该权限（GhostTab 不会主动修改文件，仅在你按下 `Tab` 时由 Winc 插入建议文本）。
- `process`（`.winc-bin/ghost-tab`）：通过 stdio JSON-RPC 运行本地 Rust 补全引擎。

### 内置敏感文件保护

GhostTab 在所有链路（当前编辑文件、已打开标签页、工作区内本地导入、LSP 定义与悬停回退——当定义位于受保护或忽略文件时直接跳过 `hover`）统一过滤敏感路径：

- `.env`、`.env.*`、`*.env`、`.envrc`、`.npmrc`、`.netrc`、`.pypirc`
- 私钥与证书（`id_rsa`、`id_ed25519`、`id_ecdsa`、`id_dsa`、`*.pem`、`*.key`、`*.p8`、`*.p12`、`*.pfx`、`*.jks`、`*.keystore`、`*.kdbx`、`*.crt`、`*.der`）
- 文件名含 `secret`、`credential`、`private_key`、`privatekey`、`passwd` 的配置/数据/脚本文件（不会误杀 `src/secret_manager.rs` 等正常代码文件）
- 内部与依赖目录（`.git/`、`.ssh/`、`.aws/`、`.gnupg/`、`node_modules/`、`target/`、`.venv/`、`venv/`）

本地磁盘导入解析严格遵循 **Fail-Closed** 边界，仅限当前工作区根目录内读取（无工作区时仅限当前文件所在目录）。打开敏感文件时，状态栏显示 `GhostTab: 已保护`，零代码出网。

### 项目级 `.ghosttabignore`

可在工作区根目录放置 `.ghosttabignore` 按项目定制规则（保存后自动生效）：

```gitignore
# 跳过当前仓库中的内部/敏感文件
*.internal.ts
config/prod/
src/**/private_*.rs

# 使用 `!` 放行特定文件
!config/secrets.example.yaml
```

## 常见问题排查

- **状态栏显示 `缺少密钥` / `缺少地址` / `缺少模型`**：点击状态栏查看提示，前往 **设置 → 插件 → GhostTab** 补全，或将 **服务商** 切换为 **Ollama（本地）**。
- **Ollama 首次补全超时**：确认已启动 `ollama serve` 且已拉取模型（`ollama pull qwen2.5-coder:7b`）；首次冷加载到显存可能耗时数秒（GhostTab 读取超时为 35 秒）。
- **Markdown / 纯文本不自动触发**：默认在 `disabledLanguages` 中，按 `Alt+\`（macOS 为 `Option+\`）可随时手动触发，或在设置中修改禁用语言。
- **调试日志**：默认仅输出 `warn` 和 `error`，排查问题时开启详细日志：
  ```bash
  GHOST_TAB_LOG=debug winc .
  ```
  可选级别：`error`、`warn`（默认）、`debug`。

## 开发与贡献

本地构建、代码架构与新增语言支持指南请参阅 [CONTRIBUTING.md](./CONTRIBUTING.md)。

## 许可证

[MIT](./LICENSE)
