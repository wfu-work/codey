<div align="center">

<img src="assets/codey.svg" width="96" height="96" alt="Codey Logo" />

# Codey

**本地优先的跨设备 AI 编程智能体工作台**

在同一个原生桌面工作区中统一调度 Claude Code、Codex、Gemini、Cursor、OpenCode、Kimi、Grok 等多种编码智能体，支持多项目隔离、持久化终端、代码编辑器、定时任务与跨设备远程协作。

[![Rust](https://img.shields.io/badge/Rust-2024_Edition-0F1115?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/UI-GPUI_Native-0F1115)](#项目架构)
[![Platform](https://img.shields.io/badge/Platform-macOS_%7C_Linux_%7C_Windows-0F1115)](#跨平台打包)
[![License](https://img.shields.io/badge/License-MIT-0F1115)](LICENSE)

[核心特性](#核心特性) · [快速开始](#快速开始) · [无头服务与 MCP](#无头服务cli-与-mcp) · [多设备互联](#多设备互联) · [项目架构](#项目架构) · [快捷键](#常用快捷键)

</div>

---

<p align="center">
  <img src="assets/screenshots/desktop-light.webp" alt="Codey 桌面主工作区：项目会话、智能体对话与代码变更对比" width="100%" />
</p>

## 核心特性

- **后台引擎优先架构**：`codey serve` 统一托管 SQLite WAL 存储、智能体会话、审批流、消息队列、定时任务与设备监听；桌面端通过鉴权常驻长连接（`DesktopSubscribe` 增量推送流 + `DesktopRpc` 复用写通道）接入，关闭窗口后任务仍可继续在后台运行。
- **多智能体统一编排**：支持 Claude Code、Codex、Gemini CLI、Antigravity、Kiro、OpenCode、Cursor Agent、Kimi、Grok 及自定义/克隆配置；提供 4 级权限控制（`full`、`edit`、`ask`、`read_only`）、Git Worktree 隔离、共享目录锁及会话中途无缝切换智能体/模型。
- **自定义 Bot 与多 Bot 群聊**：创建具备独立人设、头像、指令与工作目录的持久 Bot；一对一 Bot 对话在上下文增长时自动轮换话题，多 Bot 群聊（2–6 个 Bot）支持动态路由协作与智能体间私密委托（`codey peers` / `codey ask`）。
- **定时任务调度**：支持 `Cron`（5 段表达式 + IANA 时区）、固定间隔（`Every`，最短 5 分钟）与单次定时（`At`），具备跨进程防重入锁与运行期自动防休眠保护。
- **持久化终端工作区**：基于 `alacritty_terminal` 自绘多窗格终端复用器，支持页面/目录侧边栏、多标签、递归二叉树分屏、256 KB 历史回放、智能体运行状态自动识别、事件驱动会话同步与 CLI 编程控制（`codey term`）。
- **独立代码编辑器窗口**（`⌘E`）：懒加载文件树、多标签 Tree-sitter（16 种语言）语法高亮编辑器、Git Diff 面板与内置终端。
- **可扩展侧边面板（Surfaces，`⌥⌘T`）**：
  - **Browser**：本地原生 WebView，或远程无头 Chromium CDP 交互式投屏 + 多路本地端口转发。
  - **Preview**：本地与远程 Markdown、HTML、SVG、PDF、图片、CSV/TSV 及源码实时预览。
  - **Terminal / Files / Diff / Pull Request（`gh` CLI）/ Device（macOS iOS 模拟器）** 等丰富扩展。
- **用量与实时配额看板**：自动聚合本地与远程多款智能体的 Token 与成本日志，并实时展示订阅限额窗口。
- **跨设备远程协作**：支持局域网 / Tailscale 直连、云端中继、Noise（X25519 + ChaCha20-Poly1305）端到端加密配对以及零配置 OpenSSH 隧道。
- **全局命令搜索与国际化**：`⌘K` 一键检索命令、会话、项目与终端；内置 5 种界面语言（简体中文、繁體中文、English、日本語、한국어）与 13 套主题（含跟随系统）。

<p align="center">
  <img src="assets/screenshots/editor-light.webp" alt="Codey 代码编辑器窗口：项目文件树、语法高亮编辑与 Git Diff" width="100%" />
</p>

---

## 快速开始

### 环境要求

- **Rust**：工具链版本见 [rust-toolchain.toml](rust-toolchain.toml)（Rust 2024 Edition）
- **macOS**：macOS 12+（推荐 Apple Silicon，使用原生 Metal 渲染）
- **Linux**：需安装 WebKitGTK 4.1 与 Vulkan 驱动
- **编码智能体**：本机需已安装并登录至少一个编码智能体 CLI（如 Claude Code、Codex 等）

### 本地开发与构建

```sh
# 监听源码变更，自动编译并重启开发版（独立使用 ~/.codey-dev 数据目录）
make dev
make dev PROJECT=~/code/my-project   # 指定打开的项目目录

# 构建并启动一次调试版 .app
make run

# 构建 Release 版 macOS .app（输出至 target/codey.app，也可传自定义路径）
make release
./scripts/bundle.sh release /Applications/Codey.app

# 运行测试套件
make test          # 全 Workspace 测试
make test-core     # 仅测试纯后端 / CLI / 公共库（跳过 GPUI 编译）
```

### 严格质量检查

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings
cargo test --workspace --locked
cargo test --workspace --locked --no-default-features
```

---

## 无头服务、CLI 与 MCP

Codey 可以完全脱离桌面窗口，以纯无头服务模式部署在 Linux / macOS / Windows 服务器上：

```sh
# 编译无头单二进制（不包含 GPUI / WebView 依赖）
cargo build --release --locked --no-default-features
```

### 常用 CLI 命令

```sh
# 启动 / 管理后台服务
codey serve
codey service install
codey service status

# 设备配对与查看
codey devices
codey pair '<来自另一台设备 设置 → 设备 的授权码>'

# 会话调度（所有子命令均支持 --device <设备名> 跨机器执行）
codey threads --json
codey run --device build-server --project /srv/app --agent codex --wait "总结所有测试结果"
codey say --device build-server 123456789 --wait "运行失败的用例"

# 定时任务、持久化终端与智能体委托
codey tasks list --device build-server
codey term list --device build-server
codey peers
codey ask reviewer "帮我检查这份数据库迁移脚本"
```

### 作为 MCP 服务端接入

将本地 `codey` 注册为 stdio MCP Server，即可在支持 MCP 的客户端或智能体中直接管理设备、工作区、会话、Bot 与定时任务：

```json
{
  "mcpServers": {
    "codey": {
      "command": "codey",
      "args": ["mcp"]
    }
  }
}
```

> [!NOTE]
> 本地运行的 Claude Code 与 Codex 会话会自动注入按当前权限隔离的 `codey_tasks` MCP 服务（`codey mcp --tasks-only --with-peers`）。

---

## 多设备互联

在桌面端 **设置 → 设备** 中管理本机与其他设备的连接：

- **授权码端到端加密配对**：无需云端账号即可在两台设备之间建立 Noise 协议（X25519 + ChaCha20-Poly1305）端到端加密直连；同一局域网或 Tailscale 下自动走直连（默认 TCP 端口 `47430`，开发版 `47431`），跨网时自动回退至中继。
- **SSH 远程服务器**：直接配置 Linux / macOS 主机，首次连接时自动在远端 `~/.codey/remote` 部署并拉起 `codey serve`，通过系统 OpenSSH 客户端建立加密隧道转发，会话记录与工作目录完全归属远端服务器。
- **共享本机**：开启后，其他授权设备可在侧边栏直接查看并续写本机会话、调用本机智能体与终端。

### 数据目录与环境变量

| 构建模式 | 默认数据目录 | 说明 |
| --- | --- | --- |
| Release 正式版 | `~/.codey` | 保存 `codey.db`、设备密钥（`0600`）与隔离的智能体配置 |
| Debug 开发版（`make dev` / `make run`） | `~/.codey-dev` | 与正式版完全隔离，支持双开并存 |
| 自定义目录 | `$CODEY_HOME` | 设置环境变量即可覆盖上述默认路径 |

---

## 常用快捷键

| 快捷键 | 功能 |
| --- | --- |
| `⌘E` | 切换独立代码编辑器窗口 / 返回主界面 |
| `⌘N` | 新建会话 |
| `⌘K` | 打开全局搜索面板 |
| `⌘T` | 新建标签页 |
| `⌥⌘T` | 打开侧边扩展面板（Surface） |
| `⌘,` | 打开设置 |
| `⌘O` | 打开项目文件夹 |
| `⌘S` / `⌘W` | 保存文件 / 关闭当前标签 |
| `⌘B` | 显示 / 隐藏文件树 |
| `⌘⇧G` | 显示 / 隐藏 Git 变更面板 |
| `⌘J` 或 `` ⌃` `` | 显示 / 隐藏内置终端 |
| `⌘C` / `⌘V` / `⇧⌘K` | 终端复制 / 粘贴 / 清屏 |

---

## 项目架构

项目采用 **5-Crate Cargo Workspace** 严格单向无环分层架构，将原生 GPUI / WebView 桌面界面与无头引擎、网络传输、CLI 及多语言模块彻底解耦：

```text
codey-i18n  ◀──  codey-common  ◀──  codey-core  ◀──  codey-cli  ◀──  codey (Desktop & Binary)
```

| Crate / 路径 | 核心职责 |
| --- | --- |
| [`crates/codey-i18n/`](crates/codey-i18n) | 5 语言翻译词典（`en` / `zh-CN` / `zh-TW` / `ja` / `ko`）与系统语言检测 |
| [`crates/codey-common/`](crates/codey-common) | 零重依赖基础库：路径规范、ID 生成、主题色、标签状态、电源防休眠、纯 SVG 头像渲染 |
| [`crates/codey-core/`](crates/codey-core) | 纯无头核心引擎（零 GPUI/WebView 依赖）：状态中心 `hub/`、会话持久化 `db`（`DbWriter`）、智能体桥接 `agl_bridge/`、定时调度、用量统计、多设备同步与加密（`remote`/`peer`/`ssh`/`sync`）、PTY 与浏览器托管、本地常驻 IPC（`DesktopSubscribe` / `DesktopRpc`） |
| [`crates/codey-cli/`](crates/codey-cli) | 命令行子命令（`threads` / `tasks` / `term` / `peers` / `bots` / `groups`）与 stdio MCP 服务 |
| [`src/`](src)（根 `codey` 二进制） | 极薄主入口（`src/main.rs`）+ GPUI 原生桌面端（`workspace/`、`agent_panel/`、`settings/`、`surfaces/`、`terminal_workspace/`、`usage_panel`、`file_tree`、`git_panel` 等） |

---

## 跨平台打包

- **macOS**：通过 [scripts/bundle.sh](scripts/bundle.sh) 打包 `.app`（支持 `debug` 与 `release` 模式），自动化发布流水线见 [.github/workflows/macos.yml](.github/workflows/macos.yml)。
- **Linux**：基于 [Cargo.toml](Cargo.toml) 中的 `[package.metadata.deb]` 与 [packaging/linux/codey.desktop](packaging/linux/codey.desktop) 构建 `.deb` 与 `.tar.gz`。
- **Windows**：基于 [packaging/windows/codey.iss](packaging/windows/codey.iss)（Inno Setup）与 [packaging/windows/service.ps1](packaging/windows/service.ps1) 构建安装包与后台服务。
- **本地联调依赖**：如需本地联调 `agl`、`agc` 或 `nex`，可将 [.cargo/config.local.example.toml](.cargo/config.local.example.toml) 复制为 `.cargo/config.toml`（已被 `.gitignore` 忽略）。
- **贡献与维护规范**：详见 [CONTRIBUTING.md](CONTRIBUTING.md)（涵盖模块分层、状态容器约定、依赖锁定策略、SSH 密钥链存储及 `codey`/`codeany` 协议兼容命名边界）。

---

## 开源协议

基于 [MIT License](LICENSE) 开源。
